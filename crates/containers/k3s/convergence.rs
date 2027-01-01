use core::{net::IpAddr, time::Duration};
use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::join_all;
use http::{Request, header::AUTHORIZATION};
use itertools::Itertools;
use k8s_openapi::api::core::v1::{Node, NodeSpec, Secret};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::api::{DeleteParams, Patch, PatchParams};
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use serde_json::json;
use tokio::time::{Instant, sleep};
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;

use crate::configuration::{ENTRY, NodeName, Phase, Role, Token};
use crate::connection::connect;
use crate::errors::K3sError;
use crate::etcd;
use crate::members::{self, Activity, Database};
use crate::membership::{Action, Reason};
use crate::observation::{CONVERGENCE, Observation, Status};
use crate::planning::Members;
use crate::snapshots::{Recovery, Snapshot, Stage};

// --- [VALUES] --------------------------------------------------------------------------

const MAINTENANCE: &str = concat!(env!("CARGO_PKG_NAME"), "/maintenance");
const PAUSE: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "each action runs once somebody asks for the next one"]
pub struct Convergence<'cluster> {
    members: Members<'cluster>,
    deadline: Instant,
    fenced: BTreeSet<NodeName>,
    recovery: Option<Recovery>,
    is_repeatable: bool,
    action: Option<Action>,
}

impl Convergence<'_> {
    pub fn recovery(&self) -> Option<&Recovery> { self.recovery.as_ref().filter(|recovery| recovery.stage != Stage::Asked) }

    pub async fn next(&mut self) -> Result<Result<Option<Action>, Reason>, K3sError> {
        if let Some(action) = self.action.take() {
            let entrance = if let Action::Install { phase: Phase::Joining(join), .. } = &action { Some(join.server) } else { None };
            match self.run(action).await {
                Err(failure) if Instant::now() >= self.deadline || !(failure.is_silence() || self.has_lost(entrance, &failure).await?) => return Err(failure),
                Ok(()) if self.action.is_some() => return Ok(Ok(self.action.clone())),
                Ok(()) | Err(_) => sleep(PAUSE).await,
            }
        }
        loop {
            let observation = self.members.observe().await?;
            if self.recovery.as_ref().is_none_or(|recovery| recovery.stage == Stage::Restored) && observation.control_plane.is_ok() {
                self.fenced.retain(|node| observation.nodes.get(node).is_some_and(|status| status.registration.is_some()));
            }
            let planned = Members { fenced: &self.fenced, recovery: self.recovery.as_ref(), ..self.members }.plan(&observation);
            match planned {
                Ok(Some(action)) => {
                    if let Some(node) = action.starts() {
                        self.fenced.remove(node);
                    }
                    break Ok(Ok(Some(self.action.insert(action).clone())));
                }
                Ok(None) => break Ok(Ok(None)),
                Err(Reason::Stateless) if self.is_repeatable => {
                    self.is_repeatable = false;
                    self.recovery.iter_mut().for_each(|recovery| recovery.stage = Stage::Asked);
                }
                Err(reason) if reason.is_transient() && Instant::now() < self.deadline => sleep(PAUSE).await,
                Err(reason) => break Ok(Err(reason)),
            }
        }
    }

    pub async fn finish(mut self) -> Result<Result<(), Reason>, K3sError> {
        loop {
            match self.next().await? {
                Ok(Some(_)) => (),
                settled => break Ok(settled.map(|_| ())),
            }
        }
    }

    async fn has_lost(&self, entrance: Option<IpAddr>, failure: &K3sError) -> Result<bool, K3sError> {
        let Some(server) = entrance.filter(|_| matches!(failure, K3sError::Failed { .. })) else { return Ok(false) };
        let is_open = |status: &Status| status.votes() && status.voter().is_some_and(|member| member.address == server) && status.host().is_some_and(|host| host.activity == Activity::Running);
        Ok(!self.members.observe().await?.nodes.values().any(is_open))
    }

    async fn run(&mut self, action: Action) -> Result<(), K3sError> {
        match action {
            Action::Halt { first, recovery } => {
                let token = self.members.halt(&first, &recovery).await?;
                let Recovery { snapshot, .. } = self.recovery.insert(Recovery { stage: Stage::Begun, ..recovery });
                self.action = Some(Action::Restore { first, snapshot: snapshot.name.clone(), token });
            }
            Action::Restore { first, snapshot, token } => {
                self.members.restore(&first, &snapshot, &token).await?;
                self.recovery.iter_mut().for_each(|recovery| recovery.stage = Stage::Restored);
            }
            Action::Install { node, phase } => self.members.enter(&node, &phase).await?,
            Action::Start { node, token, .. } => self.members.restart(&node, token.as_ref()).await?,
            Action::Rotate { through, login, former } => {
                let server = self.members.reach(&through).await?;
                members::configure(&server, &former).await?;
                self.members.rotate(&server, &login).await?;
            }
            Action::Drain(node) => self.members.vacate(&node, CONVERGENCE).await?,
            Action::Readmit(node) => self.members.reopen(&node, CONVERGENCE).await?,
            Action::Expel { node, member } => {
                if self.members.topology.role(&node) != Some(Role::Server)
                    && let Ok(server) = self.members.reach(&node).await
                {
                    server.place([(ENTRY, Content::Absent)]).await?;
                }
                etcd::remove(&self.members.connect().await?, &node, &member).await?;
            }
            Action::Remove(node) => self.members.remove(&self.members.reach(&node).await?).await?,
            Action::TakeOutOfService(node) => self.members.connect().await?.take_out_of_service(&node.to_string()).await?,
            Action::Forget { node, uid } => self.members.connect().await?.remove_node(&node.to_string(), &uid).await?,
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'cluster> Members<'cluster> {
    pub async fn observe(&self) -> Result<Observation, K3sError> { Observation::read(&self.topology.members, self.machines, self.policy.answer).await }

    pub fn converge(self, patience: Duration) -> Convergence<'cluster> {
        Convergence { members: self, deadline: Instant::now() + patience, fenced: self.fenced.clone(), recovery: self.recovery.cloned(), is_repeatable: false, action: None }
    }

    pub fn recover(self, snapshot: Snapshot, patience: Duration) -> Convergence<'cluster> {
        Convergence { recovery: Some(Recovery::new(snapshot, self.recovery)), is_repeatable: true, ..self.converge(patience) }
    }
}

// --- [LIFECYCLE]

impl Members<'_> {
    pub async fn uninstall(&self) -> Result<(), K3sError> { self.each(async |_, machine| self.remove(&machine).await).await }

    pub(crate) async fn install(&self, node: &NodeName, token: &Token, phase: &Phase) -> Result<Machine, K3sError> {
        let (member, machine) = (self.topology.members.get(node).ok_or_else(|| unreached(node))?, self.reach(node).await?);
        member.install(&machine, &self.topology.release, token, phase, self.policy.start).await?;
        Ok(machine)
    }

    async fn enter(&self, node: &NodeName, phase: &Phase) -> Result<(), K3sError> {
        let token = &self.tokens.declared;
        let machine = self.install(node, token, phase).await?;
        let is_first = async || Ok::<_, K3sError>(self.plan(&self.observe().await?) == Ok(Some(Action::Install { node: node.clone(), phase: Phase::Founding })));
        if *phase == Phase::Founding && !is_first().await? {
            return members::configure(&machine, token).await;
        }
        if matches!(phase, Phase::Joining(_)) {
            let passwords = Api::<Secret>::namespaced(self.connect().await?.api().clone(), "kube-system");
            passwords.delete_opt(&format!("{node}.node-password.k3s"), &DeleteParams::default()).await.map_err(KubernetesError::from)?;
        }
        members::start(&machine, self.policy.start).await
    }

    async fn restart(&self, node: &NodeName, token: Option<&Token>) -> Result<(), K3sError> {
        let machine = self.reach(node).await?;
        if let Some(token) = token {
            members::configure(&machine, token).await?;
        }
        match members::start(&machine, self.policy.answer).await {
            Err(K3sError::NotReady { .. } | K3sError::Failed { .. }) => Ok(()),
            started => started,
        }
    }

    async fn rotate(&self, server: &Machine, login: &Token) -> Result<(), K3sError> {
        let (declared, deadline) = (&self.tokens.declared, Instant::now() + self.policy.answer);
        let login = STANDARD.encode(format!("server:{}", login.password.expose_secret()));
        let change = json!({ "newToken": declared.password.expose_secret() });
        let request = Request::put("/v1-k3s/token").header(AUTHORIZATION, format!("Basic {login}")).body(change.to_string().into_bytes())?;
        connect(nev![server.clone()]).await?.api().request_text(request).await.map_err(KubernetesError::from)?;
        while Database::read(server).await?.key.is_none_or(|key| key.token != declared.hash) {
            let reason = "its copy of the database still opens with the former token";
            (Instant::now() < deadline).ok_or_else(|| K3sError::NotReady { host: server.host().into_owned(), role: Role::Server, reason: Some(reason.to_owned()) })?;
            sleep(PAUSE).await;
        }
        Ok(())
    }

    async fn remove(&self, machine: &Machine) -> Result<(), K3sError> { members::remove(machine, &self.policy.deletes, self.policy.grace, self.policy.start).await }
}

// --- [SCHEDULING]

impl Members<'_> {
    pub async fn drain(&self, node: &NodeName) -> Result<(), K3sError> { self.vacate(node, MAINTENANCE).await }
    pub async fn readmit(&self, node: &NodeName) -> Result<(), K3sError> { self.reopen(node, MAINTENANCE).await }

    async fn vacate(&self, node: &NodeName, manager: &str) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        hold(&cluster, &name, manager, Some(NodeSpec { unschedulable: Some(true), ..NodeSpec::default() })).await?;
        NEVec::try_from_vec(cluster.drain(&name, &self.policy.drain).await?).map_or(Ok(()), |occupants| Err(K3sError::Occupied { node: node.clone(), occupants }))
    }

    async fn reopen(&self, node: &NodeName, manager: &str) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        cluster.return_to_service(&name).await?;
        Ok(hold(&cluster, &name, manager, None).await?)
    }
}

async fn hold(cluster: &Cluster, node: &str, manager: &str, spec: Option<NodeSpec>) -> Result<(), KubernetesError> {
    let nodes = Api::<Node>::all(cluster.api().clone());
    let metadata = ObjectMeta { name: Some(node.to_owned()), uid: nodes.get_metadata(node).await?.metadata.uid, ..ObjectMeta::default() };
    nodes.patch(node, &PatchParams::apply(manager).force(), &Patch::Apply(Node { metadata, spec, status: None })).await?;
    Ok(())
}

// --- [REACH]

impl Members<'_> {
    pub async fn connect(&self) -> Result<Cluster, K3sError> {
        let servers = self.machines.iter().sorted_by_key(|(node, _)| self.topology.role(node) != Some(Role::Server)).map(|(_, machine)| machine.clone()).collect();
        connect(NEVec::try_from_vec(servers).ok_or(K3sError::NoServer)?).await
    }

    pub(crate) async fn reach(&self, node: &NodeName) -> Result<Machine, K3sError> { Ok(self.machines.get(node).ok_or_else(|| unreached(node))?.current().await?.root()) }

    pub(crate) async fn each(&self, command: impl AsyncFn(&NodeName, Machine) -> Result<(), K3sError>) -> Result<(), K3sError> {
        let commands = self.machines.iter().map(async |(node, machine)| command(node, machine.current().await?.root()).await);
        join_all(commands).await.into_iter().collect()
    }
}

fn unreached(node: &NodeName) -> K3sError { K3sError::Unreached { node: node.clone() } }
