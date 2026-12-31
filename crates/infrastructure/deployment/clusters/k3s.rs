use core::fmt::Display;
use core::iter;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use serde_json::json;
use tokio::time::timeout;
use zirbana::backups::{BackupSchedule, Backups};
use zirbana::cluster::{Cluster, Distribution, K3s};
use zirbana::machine::{Machine, Reach};
use zirbana::provider::Store;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::Login;
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_firewall::{Admission, Forwarding};
use zirbana_k3s::configuration::{self, InvalidToken, Node, NodeName, Token};
use zirbana_k3s::membership::{self, Action, Cordon, Departure, Reason, Topology};
use zirbana_k3s::recovery::{Outcome, Stage};
use zirbana_k3s::release::{InvalidVersion, Release};
use zirbana_k3s::{K3sError, Members, Policy, snapshots};
use zirbana_kubernetes::nodes::{Drain, Loss, Readiness};
use zirbana_machine::facts::network::Interface;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::Scope;

use super::reports::{MemberStatus, Recovery, Rotation, TakenSnapshot};
use crate::DeploymentError;
use crate::accounts::credentials::token_variable;
use crate::errors::refused;
use crate::host::boxed;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause, Condition, Evidence, Vacancy};
use crate::state::work::clusters::{self, ClusterDetails, ClusterTokens, Member};
use crate::state::work::servers::HostedServer;
use crate::state::work::steps::StepKind;
use crate::state::work::{self, Infrastructure, Secrets};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

struct Declaration<'state> {
    cluster: Id<{ Kind::Cluster }>,
    k3s: &'state K3s,
    members: BTreeMap<Id<{ Kind::Machine }>, Member>,
    tokens: ClusterTokens,
    details: Option<&'state ClusterDetails>,
}

impl<'state> Declaration<'state> {
    fn recorded(state: &'state Snapshot, cluster: &Id<{ Kind::Cluster }>) -> Option<Self> {
        let address = Address::from(cluster);
        let clusters::Cluster { distribution: Distribution::K3s(k3s), .. } = state.work_of(&address)? else { return None };
        let details = state.outputs::<clusters::Cluster>(&address)?;
        Some(Self { cluster: cluster.clone(), k3s, members: details.members.clone(), tokens: state.secrets::<clusters::Cluster>(&address)?.clone(), details: Some(details) })
    }

    fn address(&self) -> Address { (&self.cluster).into() }

    async fn topology(&self, operator: &Operator<'_>, backups: Option<&Backups>) -> Result<Topology, DeploymentError> {
        let storage = OptionFuture::from(backups.map(|backups| self.storage(operator, &backups.store))).await.transpose()?.flatten();
        self.saving(storage, backups.and_then(|backups| backups.schedule.as_ref()))
    }

    async fn storage(&self, operator: &Operator<'_>, store: &Store) -> Result<Option<configuration::ObjectStorage>, DeploymentError> {
        let Bucket { name: bucket, endpoint, service: Service::S3 { region, .. }, login: Ok(Login::AccessKey { id: access_key, secret: secret_key }), .. } =
            operator.accounts.bucket(store, store.credential_scope()).await?
        else {
            tracing::warn!(cluster = %self.cluster, %store, "K3s signs in to a bucket with an S3 access key alone, so its snapshots stay on the disks of its servers");
            return Ok(None);
        };
        let endpoint = endpoint.parse().map_err(|failure: http::uri::InvalidUri| refused(&self.address(), format!("cannot reach {store}: {failure}")))?;
        let folder = format!("{}/{}", operator.project.name, self.cluster.name());
        Ok(Some(configuration::ObjectStorage { endpoint, region, bucket, folder, access_key, secret_key, .. }))
    }

    fn saving(&self, snapshots: Option<configuration::ObjectStorage>, schedule: Option<&BackupSchedule>) -> Result<Topology, DeploymentError> {
        const INTERVAL: &str = "etcd-snapshot-schedule-cron";
        const KEPT: [&str; 2] = ["etcd-snapshot-retention", "etcd-s3-retention"];
        const KUBELET: &str = "kubelet-arg";
        let (address, k3s) = (self.address(), self.k3s);
        let seconds = |time: quantities::Duration| Duration::from(time).as_secs().max(1);
        let times = schedule.into_iter().flat_map(|schedule| {
            let (every, keep) = (seconds(schedule.every.into()), seconds(schedule.keep));
            KEPT.map(|option| (option.to_owned(), json!(keep.div_ceil(every)))).into_iter().chain([(INTERVAL.to_owned(), json!(format!("@every {every}s")))])
        });
        let stated = k3s.settings.iter().map(|(option, value)| Ok((option.clone(), serde_json::to_value(value)?)));
        let settings = times.map(Ok).chain(stated).collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let is_reserving = settings.iter().any(|(option, value)| option.trim_end_matches('+') == KUBELET && value.to_string().contains("system-reserved"));
        (!is_reserving).ok_or_else(|| refused(&address, "cannot state `system-reserved`, as it follows from what else is placed on its machines"))?;
        let node = |machine: &Id<{ Kind::Machine }>| {
            let member = self.members.get(machine).ok_or_else(|| refused(&address, format!("has no address of {machine}")))?;
            let reserved = Some(&member.reserved).filter(|reserved| !reserved.is_empty());
            let settings = reserved.map(|reserved| (format!("{KUBELET}+"), json!([format!("system-reserved={reserved}")]))).into_iter().collect();
            Ok::<_, DeploymentError>(Node { name: node_name(machine), addresses: nev![member.address], settings, .. })
        };
        let servers = NEVec::try_from_vec(k3s.servers.iter().map(node).collect::<Result<_, _>>()?).ok_or_else(|| refused(&address, "has no server"))?;
        let agents = k3s.agents.iter().map(node).collect::<Result<_, _>>()?;
        let version = k3s.version.to_string().parse().map_err(|failure: InvalidVersion| refused(&address, failure.to_string()))?;
        let cluster = configuration::Cluster { token: self.tokens.open(&address)?, snapshots, pods: nev![k3s.pods.into()], services: nev![k3s.services.into()], settings, .. };
        let topology = Topology::new(cluster, Release { version, .. }, servers, agents).map_err(|failure| refused(&address, failure.to_string()))?;
        Ok(if self.details.is_some() { topology.founded() } else { topology })
    }
}

// --- [TOKENS]

impl ClusterTokens {
    fn open(&self, address: &Address) -> Result<Token, DeploymentError> {
        let token = self.current.as_ref().and_then(|token| self.known.get(token)).ok_or_else(|| refused(address, "has no token in the state, so nobody can open it"))?;
        parsed(address, token.expose_secret())
    }

    fn renewed(self, address: &Address) -> Result<Self, DeploymentError> {
        let secret = Snapshot::fresh_key();
        let token = parsed(address, secret.expose_secret())?.hash();
        Ok(Self { current: Some(token.clone()), former: self.current, known: self.known.into_iter().chain([(token, secret.into())]).collect() })
    }

    fn end_rotation(&mut self, snapshots: &[snapshots::Snapshot]) {
        if self.former.take().is_some() {
            self.known.retain(|token, _| Some(token) == self.current.as_ref() || snapshots.iter().any(|snapshot| snapshot.token.as_ref() == Some(token)));
        }
    }
}

fn parsed(address: &Address, token: &str) -> Result<Token, DeploymentError> { token.parse().map_err(|failure: InvalidToken| refused(address, failure.to_string())) }

// --- [INSTALLATION]

pub(super) struct Installation<'state> {
    declaration: Declaration<'state>,
    topology: Topology,
    hosts: BTreeMap<NodeName, zirbana_machine::Machine>,
    assigned: BTreeMap<Id<{ Kind::Machine }>, IpAddr>,
    policy: Policy,
}

impl<'state> Installation<'state> {
    fn new(declaration: Declaration<'state>, topology: Topology, hosts: BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>) -> Self {
        let hosts = hosts.into_iter().map(|(machine, host)| (node_name(&machine), host)).collect();
        Self { declaration, topology, hosts, assigned: BTreeMap::new(), policy: Policy { drain: Drain { accepts: [Loss::LocalData].into(), .. }, .. } }
    }

    pub(super) async fn recorded(operator: &Operator<'_>, cluster: &Id<{ Kind::Cluster }>, state: &'state Snapshot) -> Result<Option<Self>, DeploymentError> {
        let Some(mut declaration) = Declaration::recorded(state, cluster) else { return Ok(None) };
        let hosts = operator.reach(declaration.members.keys(), state).await;
        let locating = hosts.iter().filter_map(|(machine, host)| Some((machine, host, declaration.members.get(machine)?.address)));
        let locating = locating.map(async |(machine, host, former)| Ok(present_address(host, former, state.mesh_address(machine.name())).await?.map(|address| (machine.clone(), address))));
        let assigned = DeploymentError::collected(join_all(locating).await)?.into_iter().flatten().collect();
        relocate(&mut declaration.members, &assigned);
        let topology = declaration.topology(operator, state.declared.as_deref().unwrap_or(operator.environment).backup.as_ref()).await?;
        Ok(Some(Self { assigned, ..Self::new(declaration, topology, hosts) }))
    }

    const fn members(&self) -> Members<'_> { Members { topology: &self.topology, machines: &self.hosts, policy: &self.policy, .. } }

    fn waiting(&self, reason: impl Display) -> Vacancy { Vacancy::Waiting { reason: format!("{}: {reason}", self.declaration.cluster) } }

    fn vacancy(&self, settled: Result<(), Reason>) -> Vacancy { settled.map_or_else(|reason| self.waiting(said(&reason)), |()| Vacancy::Ready) }

    // --- [CONVERGENCE]

    async fn converge(&self, claimed: &Claimed<'_>, patience: Duration) -> Result<Result<(), Reason>, DeploymentError> {
        let Declaration { cluster, members, .. } = &self.declaration;
        let is_whole = claimed.environment.machines.iter().all(|machine| claimed.claim.writes(&Address::from(&machine.id)));
        let is_unadmitted = |node: &NodeName| members.keys().any(|machine| node_name(machine) == *node && claimed.unadmitted(&claimed.state(), cluster, machine).is_some());
        let before = async |step: &membership::Step| match step {
            membership::Step::Run(command)
                if is_whole
                    && let Action::Join { node, .. } = command.action()
                    && is_unadmitted(node) =>
                Ok(Some("a server it uses does not admit its next member yet".to_owned())),
            step => self.begin(claimed, step).await,
        };
        let fenced = claimed.claim.current().await?.fenced_nodes(cluster);
        Members { fenced: &fenced, ..self.members() }.converge(patience, before).await
    }

    async fn begin(&self, claimed: &Claimed<'_>, step: &membership::Step) -> Result<Option<String>, DeploymentError> {
        let membership::Step::Run(command) = step else { return Ok(None) };
        if let Some(node) = command.action().new_member() {
            self.lift(claimed, |machine| node_name(machine) == *node).await?;
        }
        tracing::info!(cluster = %self.declaration.cluster, "{command}");
        claimed.claim.admit().await?;
        Ok(None)
    }

    async fn open_ports(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let forwarded = self.topology.cluster.forwarded();
        let is_claimed = |machine: &&Machine| claimed.claim.writes(&Address::from(StepKind::Runtime(machine.id.name())));
        let members = self.declaration.members.keys().filter_map(|member| claimed.find::<Machine>(member)).filter(is_claimed);
        let opening = members.filter_map(|machine| Some((machine, self.hosts.get_key_value(&node_name(&machine.id))?))).map(async |(machine, (node, host))| {
            let opened = claimed.admit_peers(machine, host, self.topology.admissions(node), forwarded.clone()).await;
            opened.map_err(|error| error.at(&machine.id))
        });
        DeploymentError::all(join_all(opening).await.into_iter().filter_map(Result::err))
    }

    async fn lift(&self, claimed: &Claimed<'_>, includes: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Result<(), DeploymentError> {
        let (state, cluster) = (claimed.claim.current().await?, &self.declaration.cluster);
        for (machine, _) in state.conditions.iter().filter(|(machine, condition)| includes(machine) && condition.fences.contains_key(&member(cluster, machine))) {
            let lifting = async |claimed: &Claimed<'_>| claimed.lift_fences(machine.name(), &[member(cluster, machine)].into()).await;
            claimed.briefly([Address::from(machine).operation()], format_args!("take {machine} into {cluster} again"), lifting).await?;
        }
        Ok(())
    }

    // --- [REPORTS]

    pub(super) async fn observe(&self) -> Result<BTreeMap<Id<{ Kind::Machine }>, MemberStatus>, DeploymentError> {
        let observation = self.members().observe().await?;
        let votes = |node: &NodeName| observation.control_plane.as_ref().is_ok_and(|control_plane| control_plane.voters.get(node).is_some_and(|voter| voter.is_ready));
        let release = |node: &NodeName| match &observation.hosts.get(node)?.host()?.started.as_ref()?.release {
            Ok(version) => Some(version.to_string()),
            Err(InvalidVersion(version)) => Some(version.clone()),
        };
        let status = |node: NodeName| MemberStatus { release: release(&node), votes: votes(&node) };
        Ok(self.declaration.members.keys().map(|machine| (machine.clone(), status(node_name(machine)))).collect())
    }

    pub(super) async fn snapshots(&self) -> Result<Vec<snapshots::Snapshot>, DeploymentError> {
        if let Ok(snapshots) = self.members().snapshots().await {
            return Ok(snapshots);
        }
        let on_disk = self.members().snapshots_on_disk().await?;
        let recorded = self.declaration.details.into_iter().flat_map(|details| &details.snapshots);
        Ok(recorded.filter(|recorded| !on_disk.iter().any(|snapshot| snapshot.name == recorded.name)).chain(&on_disk).cloned().collect())
    }

    async fn stage(&self, name: &str) -> Result<Stage, DeploymentError> {
        if let Some(stage) = self.declaration.details.and_then(|details| details.recovery.as_ref()) {
            return Ok(stage.clone());
        }
        let snapshots = self.snapshots().await?;
        let known = || snapshots.iter().map(|snapshot| format!("`{}`", snapshot.name)).join(", ");
        let unknown = || refused(&self.declaration.address(), format!("has no snapshot `{name}` on a server that answers. There are: {}", known()));
        Ok(snapshots.iter().find(|snapshot| snapshot.name == name).cloned().ok_or_else(unknown)?.into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTALLATION]

impl Operator<'_> {
    async fn installation<'state>(&self, cluster: &Id<{ Kind::Cluster }>, state: &'state Snapshot) -> Result<Installation<'state>, DeploymentError> {
        boxed(|| Installation::recorded(self, cluster, state)).await?.ok_or_else(|| refused(&cluster.into(), "has no K3s that this environment installed"))
    }

    pub(super) async fn connect_k3s(&self, cluster: &Id<{ Kind::Cluster }>, k3s: &K3s) -> Result<zirbana_kubernetes::Cluster, DeploymentError> {
        let servers = self.reach(&k3s.servers, &self.state().await?).await;
        let servers = NEVec::try_from_vec(servers.into_values().collect()).ok_or_else(|| refused(&cluster.into(), "has no server that answers"))?;
        Ok(zirbana_k3s::connect(servers).await?)
    }

    fn unadmitted(&self, state: &Snapshot, cluster: &Id<{ Kind::Cluster }>, member: &Id<{ Kind::Machine }>) -> Option<Address> {
        let consumer = ComputeTarget::from(cluster.clone());
        let servers = state.records.keys().filter_map(|address| state.hosted_server(address)).filter(|server| server.consumers.contains(&consumer));
        servers.map(HostedServer::address).find(|server| !state.admits(self.environment, server, &member.into()))
    }
}

impl Claimed<'_> {
    pub(super) async fn converge_k3s(
        &self,
        connectivity: &Connectivity<'_>,
        cluster: &Cluster,
        k3s: &K3s,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        const PAUSE: Duration = Duration::from_secs(2);
        let (address, state) = (Address::from(&cluster.id), self.state());
        let details = state.outputs::<clusters::Cluster>(&address);
        let is_recovering = details.is_some_and(|details| details.recovery.is_some());
        (!is_recovering).ok_or_else(|| refused(&address, "has a recovery that is not over. Go on with `zirbana cluster recover`"))?;
        let known = step.request.secrets_of::<clusters::Cluster>().or_else(|| state.secrets::<clusters::Cluster>(&address)).filter(|tokens| tokens.current.is_some()).cloned();
        let tokens = known.map_or_else(|| ClusterTokens::default().renewed(&address), Ok)?;
        if step.secrets().is_none() {
            step.keep_secrets(Secrets::Cluster(tokens.clone())).await?;
        }
        let declaration = Declaration { cluster: cluster.id.clone(), k3s, members: self.locate_members(connectivity, k3s, details)?, tokens, details };
        let topology = declaration.topology(self, self.environment.backup.as_ref()).await?;
        let former = details.into_iter().flat_map(|details| details.members.keys());
        let hosts = self.reach(declaration.members.keys().chain(former).unique(), &state).await;
        let installation = Installation::new(declaration, topology, hosts);
        installation.open_ports(self).await?;
        while let Err(reason) = step.bounded(installation.converge(self, Duration::ZERO)).await?? {
            if !reason.is_transient() {
                return Err(ChangeError { address, request: None, fault: Fault::Unfinished(Pending::Awaiting(said(&reason))) }.into());
            }
            step.pause(PAUSE, &said(&reason)).await?;
        }
        installation.lift(self, |_| true).await?;
        let snapshots = installation.members().snapshots().await.unwrap_or_else(|_| details.map_or_default(|details| details.snapshots.clone()));
        let Declaration { members, tokens, .. } = installation.declaration;
        let details = ClusterDetails { members, snapshots, ..self.provide_namespace(cluster, step).await? };
        Ok(Outputs::confidential::<clusters::Cluster>(details, ClusterTokens { former: None, ..tokens }))
    }

    pub(super) async fn remove_k3s(&self, cluster: &Id<{ Kind::Cluster }>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(declaration) = Declaration::recorded(&state, cluster) else { return Ok(()) };
        let (topology, hosts) = (declaration.saving(None, None)?, self.reach(declaration.members.keys(), &state).await);
        let silent = declaration.members.keys().filter(|member| !hosts.contains_key(*member) && !state.is_down(member.name())).join(", ");
        silent.is_empty().ok_or_else(|| refused(&cluster.into(), format!("cannot be removed while {silent} does not answer")))?;
        let installation = Installation::new(declaration, topology, hosts);
        step.admit().await?;
        Ok(step.bounded(installation.members().uninstall()).await??)
    }

    async fn record_cluster(&self, cluster: &Id<{ Kind::Cluster }>, change: impl FnOnce(&mut ClusterDetails, &mut ClusterTokens)) -> Result<(), DeploymentError> {
        let address = Address::from(cluster);
        let recording = self.claim.record(&address, |record| {
            if let Some(Outputs { values: work::Outputs::Cluster(details), secrets: Secrets::Cluster(tokens) }) = record.outputs_mut() {
                change(details, tokens);
            }
        });
        Ok(recording.await?)
    }
}

// --- [MEMBERS]

impl Claimed<'_> {
    fn joined(&self, machine: &Machine) -> Option<&Id<{ Kind::Cluster }>> {
        let cluster = self.environment.clusters.iter().find(|cluster| cluster.members().any(|member| *member == machine.id))?;
        let recorded = self.state().outputs::<clusters::Cluster>(&(&cluster.id).into())?.members.contains_key(&machine.id);
        recorded.then_some(&cluster.id)
    }

    pub(crate) async fn vacate_node(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let Some(cluster) = self.joined(machine) else { return Ok(Vacancy::Ready) };
        let (state, node) = (self.state(), node_name(&machine.id));
        let installation = self.installation(cluster, &state).await?;
        if let Availability::Cordoned { cause: Cause::Replacement | Cause::Retirement, .. } = state.availability(machine) {
            let Some(topology) = installation.topology.clone().without(&node) else {
                return Ok(Vacancy::Waiting { reason: format!("{cluster} has no other server. Add one and let it join first") });
            };
            let remaining = Installation { topology, ..installation };
            return Ok(remaining.vacancy(boxed(|| remaining.converge(self, TURN)).await?));
        }
        if let Err(reason) = installation.members().observe().await?.absence(&node, Departure::Temporary) {
            return Ok(installation.waiting(reason));
        }
        self.claim.admit().await?;
        match installation.members().drain(&node, Cordon::Maintenance).await {
            Err(occupied @ K3sError::Occupied { .. }) => Ok(installation.waiting(occupied)),
            drained => Ok(drained.map(|()| Vacancy::Ready)?),
        }
    }

    pub(crate) async fn readmit_node(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let Some(cluster) = self.joined(machine) else { return Ok(Vacancy::Ready) };
        let (state, node) = (self.state(), node_name(&machine.id));
        if let Some(server) = self.unadmitted(&state, cluster, &machine.id) {
            return Ok(Vacancy::Waiting { reason: format!("{cluster}: {server} does not admit {} yet", machine.id) });
        }
        let installation = self.installation(cluster, &state).await?;
        if !installation.hosts.contains_key(&node) {
            return Ok(installation.waiting(format_args!("{} does not answer", machine.id)));
        }
        installation.assigned.contains_key(&machine.id).ok_or_else(|| refused(&cluster.into(), format!("finds no address of {} in the network of its former one", machine.id)))?;
        let others = installation.declaration.members.keys().filter(|member| **member != machine.id).map(|member| Address::from(StepKind::Runtime(member.name())));
        let parts = others.chain([cluster.into()]).collect::<Vec<_>>();
        let returned = self.beside(parts, async |beside| {
            installation.open_ports(self).await?;
            installation.open_ports(beside).await?;
            let settled = boxed(|| installation.converge(self, TURN)).await?;
            if settled.is_ok() {
                self.claim.admit().await?;
                installation.members().readmit(&node, Cordon::Maintenance).await?;
                beside.record_cluster(cluster, |details, _| relocate(&mut details.members, &installation.assigned)).await?;
            }
            Ok(installation.vacancy(settled))
        });
        Vacancy::unless_held(returned.await)
    }

    pub(crate) async fn give_up_node(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let (state, name) = (self.state(), machine.id.name());
        let Some(cluster) = self.joined(machine).filter(|_| state.is_off(name)) else { return Ok(Vacancy::Ready) };
        let fence = state.condition(name).and_then(|condition| condition.fences.get(&Address::from(&machine.id)));
        let is_proven = matches!(fence.map(|fenced| &fenced.evidence), Some(Evidence::Off { .. } | Evidence::Suspended { .. } | Evidence::Gone { .. }));
        let giving_up = async {
            let (kubernetes, node) = (self.cluster(self.declared_cluster(cluster, &state)?).await?, node_name(&machine.id).to_string());
            match kubernetes.node(&node).await?.filter(|known| !known.is_out_of_service) {
                None => Ok(Vacancy::Ready),
                Some(known) if !is_proven && known.readiness == Readiness::Ready => Ok(Vacancy::Waiting { reason: format!("{cluster} still hears from {}", machine.id) }),
                Some(_) => {
                    self.claim.admit().await?;
                    kubernetes.take_out_of_service(&node).await?;
                    Ok::<_, DeploymentError>(Vacancy::Ready)
                }
            }
        };
        timeout(TURN, Box::pin(giving_up)).await.unwrap_or_else(|_| Ok(Vacancy::Waiting { reason: format!("{cluster} does not answer") }))
    }
}

// --- [MAINTENANCE]

impl Operator<'_> {
    pub(crate) async fn maintain_clusters(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let is_steady = |cluster: &&Cluster| {
            let mut members = cluster.members().filter_map(|member| self.find::<Machine>(member));
            let is_attended = Declaration::recorded(&state, &cluster.id).and_then(|recorded| recorded.details).is_some_and(|details| details.recovery.is_none());
            !state.is_stopped() && is_attended && members.all(|member| state.availability(member).accepts_work())
        };
        let attending = self.environment.clusters.iter().filter(is_steady).map(async |cluster| {
            let attending = async |claimed: &Claimed<'_>| claimed.attend(&cluster.id).await;
            if let Err(reason) = Box::pin(self.claimed(Scope::write([Address::from(&cluster.id)]), format_args!("look after {}", cluster.id), attending)).await? {
                tracing::info!(cluster = %cluster.id, reason = said(&reason), "a cluster waits");
            }
            Ok(())
        });
        DeploymentError::all(join_all(attending).await.into_iter().filter_map(Result::err))
    }

    pub async fn snapshot_cluster(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<TakenSnapshot, DeploymentError> {
        self.require::<Cluster>(cluster)?;
        let saving = async |claimed: &Claimed<'_>| {
            let state = claimed.state();
            let installation = claimed.installation(cluster, &state).await?;
            let taken = installation.members().take_snapshot(cluster.name().as_ref()).await?;
            let snapshots = installation.members().snapshots().await?;
            claimed.record_cluster(cluster, |details, _| details.snapshots = snapshots).await?;
            Ok(taken.into())
        };
        Box::pin(self.claimed(Scope::write([Address::from(cluster)]), format_args!("save {cluster}"), saving)).await
    }

    pub async fn rotate_cluster(&self, cluster: &Id<{ Kind::Cluster }>, is_applied: bool) -> Result<Rotation, DeploymentError> {
        let (declared, address) = (self.require(cluster)?, Address::from(cluster));
        let rotating = async |claimed: &Claimed<'_>| {
            let tokens = claimed.state().secrets::<clusters::Cluster>(&address).cloned().unwrap_or_default();
            tokens.open(&address)?;
            if tokens.former.is_none() {
                let renewed = tokens.renewed(&address)?;
                claimed.record_cluster(cluster, |_, tokens| *tokens = renewed).await?;
            }
            let unfinished = |reason| Err(refused(&address, format!("has not changed its token everywhere yet, as {}. Run the command again afterwards", said(&reason))));
            claimed.attend(cluster).await?.or_else(unfinished)
        };
        if is_applied {
            Box::pin(self.claimed(whole(declared), format_args!("rotate {cluster}"), rotating)).await?;
        }
        Ok(Rotation { cluster: cluster.clone(), applied: is_applied })
    }

    pub async fn recover_cluster(&self, cluster: &Id<{ Kind::Cluster }>, snapshot: &str, is_applied: bool) -> Result<Recovery, DeploymentError> {
        let (declared, state) = (self.require(cluster)?, self.state().await?);
        let next = self.installation(cluster, &state).await?.stage(snapshot).await?.to_string();
        let volumes = if is_applied {
            let former = self.accounts.credentials().await?.names.get(token_variable(cluster).as_ref()).cloned();
            let recovering = async |claimed: &Claimed<'_>| claimed.restore_cluster(cluster, snapshot, former.as_ref().map(ExposeSecret::expose_secret)).await;
            Box::pin(self.claimed(whole(declared), format_args!("recover {cluster}"), recovering)).await?
        } else {
            Vec::new()
        };
        Ok(Recovery { cluster: cluster.clone(), snapshot: snapshot.to_owned(), next, volumes, applied: is_applied })
    }
}

fn whole(cluster: &Cluster) -> Scope { Scope::write(iter::once(Address::from(&cluster.id)).chain(cluster.members().map(Address::from))) }

impl Claimed<'_> {
    async fn attend(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<Result<(), Reason>, DeploymentError> {
        const UNATTENDED: Duration = Duration::from_mins(30);
        let state = self.state();
        let installation = self.installation(cluster, &state).await?;
        let settled = self.while_held(async || installation.converge(self, UNATTENDED).await).await?;
        let snapshots = installation.members().snapshots().await?;
        let recording = self.record_cluster(cluster, |details, tokens| {
            if settled.is_ok() {
                tokens.end_rotation(&snapshots);
            }
            details.snapshots = snapshots;
        });
        recording.await?;
        Ok(settled)
    }

    async fn restore_cluster(&self, cluster: &Id<{ Kind::Cluster }>, snapshot: &str, former: Option<&str>) -> Result<Vec<String>, DeploymentError> {
        const WITHIN: Duration = Duration::from_hours(1);
        let (address, state) = (Address::from(cluster), self.state());
        let (installation, fenced) = (self.installation(cluster, &state).await?, state.fenced_nodes(cluster));
        let (stage, tokens) = (installation.stage(snapshot).await?, &installation.declaration.tokens);
        let hash = match &stage {
            Stage::Checking { snapshot } | Stage::Stopping { snapshot, .. } | Stage::Restoring { snapshot, .. } => snapshot.token.as_ref(),
            Stage::Clearing { .. } | Stage::Starting | Stage::Rejoining | Stage::Resuming => None,
        };
        let known = hash.and_then(|hash| tokens.known.get(hash)).map(|token| token.expose_secret());
        let token = former.or(known).map_or_else(|| tokens.open(&address), |token| parsed(&address, token))?;
        installation.open_ports(self).await?;
        let (members, record) = (Members { fenced: &fenced, ..installation.members() }, async |stage: Option<Stage>| self.record_cluster(cluster, |details, _| details.recovery = stage).await);
        let save = async |stage: Stage| {
            if let Stage::Restoring { first, .. } = &stage {
                installation.lift(self, |machine| node_name(machine) == *first).await?;
            }
            record(Some(stage)).await
        };
        match self.while_held(async || members.recover(stage, &token, WITHIN, save, async |step| installation.begin(self, step).await).await).await? {
            Outcome::Recovered { volumes } => {
                let recording = self.record_cluster(cluster, |details, _| {
                    details.recovery = None;
                    relocate(&mut details.members, &installation.assigned);
                });
                recording.await?;
                installation.lift(self, |_| true).await?;
                Ok(volumes.iter().map(ToString::to_string).collect())
            }
            undone @ Outcome::Undone => {
                record(None).await?;
                Err(refused(&address, undone.to_string()))
            }
            waiting @ Outcome::Waiting(_) => Err(refused(&address, format!("{waiting}. Run the command again afterwards"))),
        }
    }
}

// --- [ADDRESSES]

pub(crate) fn node_name(machine: &Id<{ Kind::Machine }>) -> NodeName { NodeName::from(AsRef::<str>::as_ref(machine.name())) }

impl Operator<'_> {
    fn locate_members(&self, connectivity: &Connectivity<'_>, k3s: &K3s, details: Option<&ClusterDetails>) -> Result<BTreeMap<Id<{ Kind::Machine }>, Member>, DeploymentError> {
        let locate = |member: &Id<{ Kind::Machine }>| {
            let own = connectivity.hosts.host(&member.into()).map_or_default(|host| host.addresses.iter().copied().filter(IpAddr::is_ipv4).collect::<Vec<_>>());
            let is_reached = |address: &IpAddr| {
                let mut others = k3s.members().filter(|other| *other != member);
                others.all(|other| connectivity.hosts.between(&other.into(), &member.into()).any(|route| route.to.is_some_and(|to| to.address == Some(*address))))
            };
            let known = details.and_then(|details| details.members.get(member)).map(|known| known.address).filter(|known| own.is_empty() || own.contains(known));
            let machine = self.find::<Machine>(member);
            let dialed = machine.and_then(|machine| if let Reach::Direct(host, _) = machine.reach() { host.to_string().parse::<IpAddr>().ok() } else { None });
            let chosen = known.or_else(|| own.iter().copied().find(is_reached)).or_else(|| own.iter().copied().find(IpAddr::is_global));
            let address = chosen.or(dialed.filter(|dialed| own.contains(dialed)));
            let unlocated = || refused(&member.into(), "has no address at which the other members of its cluster reach it. Give them a network or a mesh in common");
            let reserved = connectivity.placement.reserved.get(member).map_or_default(clusters::amounts);
            Ok((member.clone(), Member { address: address.ok_or_else(unlocated)?, reserved, .. }))
        };
        k3s.members().map(locate).collect()
    }
}

async fn present_address(machine: &zirbana_machine::Machine, former: IpAddr, meshed: Option<IpAddr>) -> Result<Option<IpAddr>, DeploymentError> {
    let interfaces = Interface::observe(machine).await?;
    let assigned = || interfaces.iter().flat_map(|interface| &interface.addresses);
    let own = |address: IpAddr| assigned().any(|assigned| assigned.ip == address);
    let beside = assigned().find(|assigned| assigned.network().contains(&former)).map(|assigned| assigned.ip);
    let global = assigned().map(|assigned| assigned.ip).find(|address| address.is_ipv4() && former.is_global() && address.is_global());
    Ok(Some(former).filter(|former| own(*former)).or(beside).or(meshed.filter(|address| own(*address))).or(global))
}

fn relocate(members: &mut BTreeMap<Id<{ Kind::Machine }>, Member>, assigned: &BTreeMap<Id<{ Kind::Machine }>, IpAddr>) {
    members.iter_mut().filter_map(|(machine, member)| Some((member, assigned.get(machine)?))).for_each(|(member, address)| member.address = *address);
}

// --- [RECORDS]

fn member(cluster: &Id<{ Kind::Cluster }>, machine: &Id<{ Kind::Machine }>) -> Address { Address::from(cluster).child(Segment::Machine(machine.name().clone())) }

impl Snapshot {
    fn fenced_nodes(&self, cluster: &Id<{ Kind::Cluster }>) -> BTreeSet<NodeName> {
        let is_fenced = |(machine, Condition { fences, .. }): &(&Id<{ Kind::Machine }>, &Condition)| {
            let is_proven = !self.is_lost(machine.name()) || self.is_off(machine.name());
            fences.contains_key(&member(cluster, machine)) || is_proven && fences.contains_key(&Address::from(*machine))
        };
        self.conditions.iter().filter(is_fenced).map(|(machine, _)| node_name(machine)).collect()
    }

    pub(crate) fn node_admissions(&self, machine: &Id<{ Kind::Machine }>) -> (BTreeSet<Admission>, BTreeSet<Forwarding>) {
        let clusters = self.works::<clusters::Cluster>().filter_map(|(address, _)| Declaration::recorded(self, &Id::try_from(address).ok()?));
        let joined = clusters.filter(|recorded| recorded.members.contains_key(machine)).filter_map(|recorded| recorded.saving(None, None).ok());
        let (admissions, forwarded): (Vec<_>, Vec<_>) = joined.map(|topology| (topology.admissions(&node_name(machine)), topology.cluster.forwarded())).unzip();
        (admissions.into_iter().flatten().collect(), forwarded.into_iter().flatten().collect())
    }
}

// --- [FAILURES]

fn said(reason: &Reason) -> String {
    match reason {
        Reason::Stateless => format!("{reason} with `zirbana cluster recover`"),
        reason => reason.to_string(),
    }
}

impl From<K3sError> for DeploymentError {
    fn from(error: K3sError) -> Self { Self::foreign(error.kind().into(), error) }
}
