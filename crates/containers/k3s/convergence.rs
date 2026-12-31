use core::convert::identity;
use core::fmt::Debug;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::{OptionFuture, join_all};
use http::{Request, header::AUTHORIZATION};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use k8s_openapi::ClusterResourceScope;
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::storage::v1::VolumeAttachment;
use kube::api::{ListParams, Patch, PatchParams};
use kube::{Api, Resource, ResourceExt};
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::time::{Instant, sleep, timeout};
use zirbana_kubernetes::nodes::{self, Drain, Readiness};
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;

use crate::configuration::{NodeName, Phase, Role, Token};
use crate::connection::{address, connect};
use crate::errors::K3sError;
use crate::etcd;
use crate::members::{self, Data, Database, Host, Milestone, Store};
use crate::membership::{Action, Command, ControlPlane, Cordon, Installation, Observation, Reason, Registration, Step, System, Topology, Voter};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PAUSE: Duration = Duration::from_secs(1);

const CORDON: &str = concat!(env!("CARGO_PKG_NAME"), "/cordon");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Members<'cluster> {
    pub topology: &'cluster Topology,
    pub machines: &'cluster BTreeMap<NodeName, Machine>,
    pub fenced: &'cluster BTreeSet<NodeName> = const { &BTreeSet::new() },
    pub policy: &'cluster Policy = const { &Policy { .. } },
}

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub answer: Duration = Duration::from_secs(20),
    pub start: Duration = Duration::from_mins(10),
    pub grace: Duration = Duration::from_secs(30),
    pub drain: Drain = Drain { .. },
    pub deletes: BTreeSet<Data> = BTreeSet::new(),
}

pub impl(crate) trait Approval {
    type Error: From<K3sError>;

    fn withheld(self) -> Result<Option<String>, Self::Error>;
}

impl Approval for () {
    type Error = K3sError;

    fn withheld(self) -> Result<Option<String>, K3sError> { Ok(None) }
}

impl<E: From<K3sError>> Approval for Result<Option<String>, E> {
    type Error = E;

    fn withheld(self) -> Self { self }
}

impl Policy {
    pub(crate) fn until(&self, deadline: Instant) -> Self {
        let left = deadline.saturating_duration_since(Instant::now());
        Self { start: self.start.min(left), drain: Drain { within: self.drain.within.min(left), ..self.drain.clone() }, ..self.clone() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Members<'_> {
    pub async fn observe(&self) -> Result<Observation, K3sError> {
        let Self { machines, policy: &Policy { answer, .. }, .. } = *self;
        let readings = machines.iter().map(async |(node, machine)| match timeout(answer, Installation::read(machine)).await {
            Ok(Ok(installation)) => Ok(Either::Left((node.clone(), installation))),
            Ok(Err(failure)) if !failure.is_silence() => Err(failure),
            Ok(Err(_)) | Err(_) => Ok(Either::Right(node.clone())),
        });
        let readings = join_all(readings).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let (hosts, silent): (BTreeMap<_, _>, BTreeSet<_>) = readings.into_iter().partition_map(identity);
        let control_plane = match timeout(answer, ControlPlane::read(&hosts, machines)).await {
            Err(elapsed) => Err(Some(elapsed.to_string())),
            Ok(Err(failure)) if matches!(failure.kind(), ErrorKind::PermissionDenied | ErrorKind::InvalidInput) => return Err(failure),
            Ok(Err(failure)) => Err(Some(Report::new(failure).to_string())),
            Ok(Ok(control_plane)) => control_plane.ok_or(None),
        };
        Ok(Observation { hosts, silent, control_plane })
    }

    pub async fn next(&self) -> Result<Step, K3sError> { Ok(self.topology.next(&self.observe().await?, self.fenced)) }
}

impl Installation {
    async fn read(machine: &Machine) -> Result<Self, K3sError> {
        const SYSTEM: [&str; 3] = ["/etc/machine-id", "/proc/sys/kernel/random/boot_id", "/sys/class/dmi/id/product_uuid"];
        let machine = machine.current().await?.root();
        match Host::observe(&machine).await? {
            Some(host) => Ok(Self::K3s(host.into())),
            None => {
                let files = machine.contents::<Vec<u8>>(SYSTEM.map(Path::new)).await?;
                let id = |path: &str| files.get(Path::new(path)).map(|id| String::from_utf8_lossy(id.trim_ascii()).into_owned()).filter(|id| !id.is_empty());
                let [machine_id, boot_id, uuid] = SYSTEM.map(id);
                Ok(Self::None(System { machine_id, boot_id, uuid }))
            }
        }
    }
}

impl ControlPlane {
    async fn read(hosts: &BTreeMap<NodeName, Installation>, machines: &BTreeMap<NodeName, Machine>) -> Result<Option<Self>, K3sError> {
        let holders = hosts.iter().filter_map(|(node, installation)| match &installation.host()?.database {
            database @ (Database::Initialized(Store { member: Some(_), .. }) | Database::Reset(Store { member: Some(_), .. })) => Some((node, database, machines.get(node)?)),
            Database::Initialized(_) | Database::Reset(_) | Database::None | Database::Tombstone => None,
        });
        let holders = holders.collect::<Vec<_>>();
        let Some(servers) = NEVec::try_from_vec(holders.iter().map(|(.., server)| (*server).clone()).collect()) else { return Ok(None) };
        let cluster = connect(servers).await?;
        let loopback = address(cluster.server()).ok_or(K3sError::NoServer)?.ip();
        let probes = holders.iter().map(async |(node, _, server)| match server.current().await {
            Ok(server) => ((*node).clone(), etcd::is_ready(&server, loopback).await),
            Err(_) => ((*node).clone(), false),
        });
        let (members, nodes, volumes, renewals, probes) = tokio::join!(etcd::members(&cluster), list::<Node>(&cluster), attached(&cluster), renewals(&cluster), join_all(probes));
        let (members, nodes, mut volumes, renewals) = (members?, nodes?, volumes?, renewals?);
        let probes = probes.into_iter().collect::<BTreeMap<_, _>>();
        let is_member = |database: &Database| members.iter().any(|member| database.holds(&member.name));
        let others = holders.iter().filter(|(node, database, _)| probes.get(*node) == Some(&true) && !is_member(database)).map(|(node, ..)| (*node).clone()).collect();
        let nodes = nodes.into_iter().map(|node| (volumes.remove(&node.name_any()).unwrap_or_default(), node)).collect::<Vec<_>>();
        let nodes = join_all(nodes.into_iter().map(async |(volumes, node)| Registration::read(&cluster, node, volumes).await)).await;
        let nodes = nodes.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let (voters, joining): (BTreeMap<_, _>, Vec<_>) = members.into_iter().partition_map(|member| match member.node() {
            Some(node) if !member.is_learner => {
                let is_ready = if hosts.contains_key(&node) { probes.get(&node) == Some(&true) } else { nodes.get(&node).is_some_and(votes) };
                Either::Left((node, Voter { member, is_ready }))
            }
            Some(_) | None => Either::Right(member),
        });
        Ok(Some(Self { voters, joining, others, nodes, renewals }))
    }
}

impl Registration {
    async fn read(cluster: &Cluster, node: Node, volumes: BTreeSet<String>) -> Result<(NodeName, Self), K3sError> {
        let (cordon, node) = (cordon_of(&node), nodes::Node::from(node));
        let occupants = match node.readiness {
            Readiness::Ready if node.is_schedulable && !node.is_out_of_service => None,
            Readiness::Ready | Readiness::NotReady { .. } | Readiness::Silent { .. } => Some(cluster.occupants(&node.name).await?),
        };
        Ok((NodeName::from(node.name.as_str()), Self { node, cordon, occupants, volumes }))
    }
}

fn cordon_of(node: &Node) -> Option<Cordon> { node.annotations().get(CORDON)?.parse().ok() }

fn votes(Registration { node, .. }: &Registration) -> bool {
    node.readiness == Readiness::Ready && node.conditions.iter().any(|condition| condition.type_ == "EtcdIsVoter" && condition.status == "True")
}

async fn attached(cluster: &Cluster) -> Result<BTreeMap<String, BTreeSet<String>>, KubernetesError> {
    let volumes = list::<VolumeAttachment>(cluster).await?.into_iter().map(|attachment| {
        let name = attachment.name_any();
        (attachment.spec.node_name, attachment.spec.source.persistent_volume_name.unwrap_or(name))
    });
    Ok(volumes.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect())
}

async fn renewals(cluster: &Cluster) -> Result<BTreeMap<String, Timestamp>, KubernetesError> {
    const CONTROLLERS: [&str; 2] = ["kube-controller-manager", "kube-scheduler"];
    let leases = Api::<Lease>::namespaced(cluster.api().clone(), "kube-system").list(&ListParams::default()).await?;
    let led = leases.items.into_iter().filter(|lease| CONTROLLERS.contains(&lease.name_any().as_str()));
    Ok(led.filter_map(|lease| Some((lease.name_any(), Timestamp::from_second(lease.spec?.renew_time?.0.as_second()).ok()?))).collect())
}

// --- [EXECUTION]

impl Members<'_> {
    pub async fn converge<Answer: Approval>(&self, patience: Duration, before: impl AsyncFn(&Step) -> Answer) -> Result<Result<(), Reason>, Answer::Error> {
        let (deadline, mut fenced) = (Instant::now() + patience, self.fenced.clone());
        loop {
            let observation = self.observe().await?;
            if let Ok(control_plane) = &observation.control_plane {
                fenced.retain(|node| control_plane.nodes.contains_key(node));
            }
            let step = self.topology.next(&observation, &fenced);
            match (before(&step).await.withheld()?.map(Reason::Withheld), step) {
                (None, Step::Settled) => break Ok(Ok(())),
                (None, Step::Run(command)) => {
                    if let Some(node) = command.action().new_member() {
                        fenced.remove(node);
                    }
                    match self.run(command).await {
                        Err(failure) if !failure.is_silence() || Instant::now() >= deadline => break Err(failure.into()),
                        Ok(()) | Err(_) => (),
                    }
                }
                (Some(reason), _) | (None, Step::Wait(reason)) if reason.is_transient() && Instant::now() < deadline => (),
                (Some(reason), _) | (None, Step::Wait(reason)) => break Ok(Err(reason)),
            }
            sleep(PAUSE).await;
        }
    }

    pub async fn run(&self, command: Command) -> Result<(), K3sError> {
        let Self { topology, policy, .. } = *self;
        match command.into_action() {
            Action::Found(node) => self.install(&node, &Phase::Founding).await,
            Action::Join { node, join, .. } => self.install(&node, &Phase::Joining(join)).await,
            Action::Update { node, join } => self.install(&node, &join.map_or(Phase::Voting, Phase::Joining)).await,
            Action::Start { nodes, role, .. } => {
                let started = nodes.iter().map(async |node| members::start(&self.reach(node).await?, role, Milestone::Process, policy.start).await);
                join_all(started).await.into_iter().collect()
            }
            Action::Redirect { node, join, .. } => {
                let machine = self.reach(&node).await?;
                members::configure(&machine, &topology.cluster.token, &Phase::Joining(join)).await?;
                members::start(&machine, Role::Agent, Milestone::Readiness, policy.start).await
            }
            Action::Rotate { through, login, former } => {
                let server = self.reach(&through).await?;
                members::configure(&server, &former, &Phase::Voting).await?;
                rotate(&server, &login, &topology.cluster.token).await?;
                self.rotated(&server).await
            }
            Action::Open { node, token } => {
                let server = self.reach(&node).await?;
                members::configure(&server, &token, &Phase::Voting).await?;
                members::start(&server, Role::Server, Milestone::Process, policy.start).await
            }
            Action::Drain(node) => self.drain(&node, Cordon::Convergence).await,
            Action::Readmit(node) => self.readmit(&node, Cordon::Convergence).await,
            Action::Expel { node, member } => {
                let leaving = self.machines.get(&node).filter(|_| topology.role(&node) != Some(Role::Server));
                if let Some(Ok(server)) = OptionFuture::from(leaving.map(Machine::current)).await {
                    members::confirm(&server).await?;
                }
                etcd::remove(&self.connect().await?, &node, &member).await
            }
            Action::Remove(node) => self.remove(&self.reach(&node).await?).await,
            Action::TakeOutOfService(node) => Ok(self.connect().await?.take_out_of_service(&node.to_string()).await?),
            Action::Forget { node, uid } => Ok(self.connect().await?.remove_node(&node.to_string(), &uid).await?),
        }
    }

    async fn rotated(&self, server: &Machine) -> Result<(), K3sError> {
        let (server, declared, deadline) = (server.root(), self.topology.cluster.token.hash(), Instant::now() + self.policy.answer);
        loop {
            match Store::read(&server, None).await?.key {
                Some(key) if key.token == declared => break Ok(()),
                Some(_) | None if Instant::now() < deadline => sleep(PAUSE).await,
                Some(_) | None => {
                    let reason = Some("its copy of the database still opens with the former token".to_owned());
                    break Err(K3sError::NotReady { host: server.host().into_owned(), role: Role::Server, reason });
                }
            }
        }
    }

    async fn install(&self, node: &NodeName, phase: &Phase) -> Result<(), K3sError> {
        let Self { topology, policy, .. } = *self;
        let (member, machine) = (topology.member(node).ok_or_else(|| unreached(node))?, self.reach(node).await?);
        member.install(&machine, &topology.release, &topology.cluster.token, phase, policy.start).await?;
        if *phase == Phase::Founding && !matches!(self.next().await?, Step::Run(command) if *command.action() == Action::Found(node.clone())) {
            return members::confirm(&machine).await;
        }
        members::start(&machine, member.role, Milestone::Readiness, policy.start).await?;
        match member.role {
            Role::Server => members::confirm(&machine).await,
            Role::Agent => Ok(()),
        }
    }

    pub async fn uninstall(&self) -> Result<(), K3sError> { self.each(async |_, machine| self.remove(&machine).await).await }

    async fn remove(&self, machine: &Machine) -> Result<(), K3sError> {
        let Policy { deletes, grace, start, .. } = self.policy;
        let retained = [Data::Snapshots, Data::Volumes].into_iter().filter(|data| !deletes.contains(data)).collect();
        members::remove(machine, &retained, *grace, *start).await
    }
}

async fn rotate(server: &Machine, login: &Token, declared: &Token) -> Result<(), K3sError> {
    let login = STANDARD.encode(format!("server:{}", login.password.expose_secret()));
    let change = json!({ "newToken": declared.password.expose_secret() });
    let request = Request::put("/v1-k3s/token").header(AUTHORIZATION, format!("Basic {login}")).body(change.to_string().into_bytes())?;
    connect(nev![server.clone()]).await?.api().request_text(request).await.map_err(KubernetesError::from)?;
    Ok(())
}

// --- [SCHEDULING]

impl Members<'_> {
    pub async fn drain(&self, node: &NodeName, cordon: Cordon) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        if is_open_to(cordon, &registered(&cluster, &name).await?) {
            mark(&cluster, &name, Some(cordon)).await?;
        }
        NEVec::try_from_vec(cluster.drain(&name, &self.policy.drain).await?).map_or(Ok(()), |occupants| Err(K3sError::Occupied { node: node.clone(), occupants }))
    }

    pub async fn readmit(&self, node: &NodeName, cordon: Cordon) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        cluster.return_to_service(&name).await?;
        if cordon_of(&registered(&cluster, &name).await?) == Some(cordon) {
            mark(&cluster, &name, None).await?;
        }
        Ok(())
    }
}

fn is_open_to(cordon: Cordon, node: &Node) -> bool {
    let is_schedulable = node.spec.as_ref().is_none_or(|spec| spec.unschedulable != Some(true));
    is_schedulable || cordon_of(node).is_some_and(|former| former < cordon)
}

async fn registered(cluster: &Cluster, node: &str) -> Result<Node, KubernetesError> { Ok(Api::<Node>::all(cluster.api().clone()).get(node).await?) }

async fn mark(cluster: &Cluster, node: &str, cordon: Option<Cordon>) -> Result<(), KubernetesError> {
    let change = json!({ "metadata": { "annotations": { (CORDON): cordon.map(|cordon| cordon.to_string()) } }, "spec": { "unschedulable": cordon.map(|_| true) } });
    Api::<Node>::all(cluster.api().clone()).patch(node, &PatchParams::default(), &Patch::Merge(change)).await?;
    Ok(())
}

// --- [REACH]

impl Members<'_> {
    pub async fn connect(&self) -> Result<Cluster, K3sError> {
        let servers = self.machines.iter().sorted_by_key(|(node, _)| self.topology.role(node) != Some(Role::Server)).map(|(_, machine)| machine.clone()).collect();
        connect(NEVec::try_from_vec(servers).ok_or(K3sError::NoServer)?).await
    }

    pub(crate) async fn reach(&self, node: &NodeName) -> Result<Machine, K3sError> { Ok(self.machines.get(node).ok_or_else(|| unreached(node))?.current().await?) }

    pub(crate) async fn each(&self, command: impl AsyncFn(&NodeName, Machine) -> Result<(), K3sError>) -> Result<(), K3sError> {
        let commands = self.machines.iter().map(async |(node, machine)| command(node, machine.current().await?).await);
        join_all(commands).await.into_iter().collect()
    }
}

pub(crate) fn unreached(node: &NodeName) -> K3sError { K3sError::Unreached { node: node.clone() } }

pub(crate) async fn list<K>(cluster: &Cluster) -> Result<Vec<K>, KubernetesError>
where K: Resource<DynamicType = (), Scope = ClusterResourceScope> + Clone + Debug + DeserializeOwned {
    Ok(Api::<K>::all(cluster.api().clone()).list(&ListParams::default()).await?.items)
}
