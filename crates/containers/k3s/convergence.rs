use core::time::Duration;
use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::future::join_all;
use http::{Request, header::AUTHORIZATION};
use itertools::Itertools;
use k8s_openapi::api::core::v1::{Node, Secret};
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
use crate::members::{self, Data, Database};
use crate::membership::{Action, Reason};
use crate::observation::{CORDON, Cordon, Observation};
use crate::planning::{Members, Policy};
use crate::snapshots::{Recovery, Stage};

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "each action runs once somebody asks for the next one"]
pub struct Convergence<'cluster> {
    members: Members<'cluster>,
    deadline: Instant,
    fenced: BTreeSet<NodeName>,
    recovery: Option<Recovery>,
    action: Option<Action>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONVERGENCE]

impl<'cluster> Members<'cluster> {
    pub async fn observe(&self) -> Result<Observation, K3sError> { Observation::read(self.machines, self.policy.answer).await }

    pub fn converge(self, patience: Duration) -> Convergence<'cluster> {
        Convergence { members: self, deadline: Instant::now() + patience, fenced: self.fenced.clone(), recovery: self.recovery.cloned(), action: None }
    }
}

impl Convergence<'_> {
    pub async fn next(&mut self) -> Result<Result<Option<&Action>, Reason>, K3sError> {
        if let Some(action) = self.action.take() {
            match self.run(action).await {
                Ok(Some(following)) => return Ok(Ok(Some(self.action.insert(following)))),
                Err(failure) if !failure.is_silence() || Instant::now() >= self.deadline => return Err(failure),
                Ok(None) | Err(_) => sleep(PAUSE).await,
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
                    if let Some(node) = action.new_member() {
                        self.fenced.remove(node);
                    }
                    break Ok(Ok(Some(self.action.insert(action))));
                }
                Ok(None) => break Ok(Ok(None)),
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

    async fn run(&mut self, action: Action) -> Result<Option<Action>, K3sError> {
        match action {
            Action::Halt { first, recovery } => {
                let token = self.members.halt(&first, &recovery).await?;
                return Ok(Some(Action::Restore { first, recovery: Recovery { stage: Stage::Begun, ..recovery }, token }));
            }
            Action::Restore { first, recovery, token } => {
                let Recovery { snapshot, stage } = self.recovery.insert(recovery);
                self.members.restore(&first, &snapshot.name, &token).await?;
                *stage = Stage::Restored;
            }
            Action::Resume { first, .. } => members::begin(&self.members.reach(&first).await?, self.members.policy.answer).await?,
            Action::Found(node) => self.members.enter(&node, &Phase::Founding).await?,
            Action::Join { node, join } => self.members.enter(&node, &Phase::Joining(join)).await?,
            Action::Update { node, join } => self.members.enter(&node, &join.map_or(Phase::Voting, Phase::Joining)).await?,
            Action::Start { node, token, .. } => {
                let machine = self.members.reach(&node).await?;
                if let Some(token) = &token {
                    members::configure(&machine, token).await?;
                }
                members::begin(&machine, self.members.policy.answer).await?;
            }
            Action::Rotate { through, login, former } => {
                let server = self.members.reach(&through).await?;
                members::configure(&server, &former).await?;
                self.members.rotate(&server, &login).await?;
            }
            Action::Drain(node) => self.members.drain(&node, Cordon::Convergence).await?,
            Action::Readmit(node) => self.members.readmit(&node, Cordon::Convergence).await?,
            Action::Expel { node, member } => {
                if self.members.topology.role(&node) != Some(Role::Server)
                    && let Ok(server) = self.members.reach(&node).await
                {
                    server.root().place([(ENTRY, Content::Absent)]).await?;
                }
                etcd::remove(&self.members.connect().await?, &node, &member).await?;
            }
            Action::Remove(node) => self.members.remove(&self.members.reach(&node).await?).await?,
            Action::TakeOutOfService(node) => self.members.connect().await?.take_out_of_service(&node.to_string()).await?,
            Action::Forget { node, uid } => self.members.connect().await?.remove_node(&node.to_string(), &uid).await?,
        }
        Ok(None)
    }
}

// --- [MEMBERS]

impl Members<'_> {
    async fn enter(&self, node: &NodeName, phase: &Phase) -> Result<(), K3sError> {
        let token = &self.tokens.declared;
        let (machine, role) = self.install(node, token, phase).await?;
        let is_first = async || Ok::<_, K3sError>(self.plan(&self.observe().await?) == Ok(Some(Action::Found(node.clone()))));
        if *phase == Phase::Founding && !is_first().await? {
            return members::configure(&machine, token).await;
        }
        if matches!(phase, Phase::Joining(_)) {
            let passwords = Api::<Secret>::namespaced(self.connect().await?.api().clone(), "kube-system");
            passwords.delete_opt(&format!("{node}.node-password.k3s"), &DeleteParams::default()).await.map_err(KubernetesError::from)?;
        }
        members::start(&machine, role, self.policy.start).await
    }

    pub(crate) async fn install(&self, node: &NodeName, token: &Token, phase: &Phase) -> Result<(Machine, Role), K3sError> {
        let (member, machine) = (self.topology.members.get(node).ok_or_else(|| unreached(node))?, self.reach(node).await?);
        member.install(&machine, &self.topology.release, token, phase, self.policy.start).await?;
        Ok((machine, member.role))
    }

    async fn rotate(&self, server: &Machine, login: &Token) -> Result<(), K3sError> {
        let (declared, deadline) = (&self.tokens.declared, Instant::now() + self.policy.answer);
        let login = STANDARD.encode(format!("server:{}", login.password.expose_secret()));
        let change = json!({ "newToken": declared.password.expose_secret() });
        let request = Request::put("/v1-k3s/token").header(AUTHORIZATION, format!("Basic {login}")).body(change.to_string().into_bytes())?;
        connect(nev![server.clone()]).await?.api().request_text(request).await.map_err(KubernetesError::from)?;
        while Database::read(&server.root()).await?.key.is_none_or(|key| key.token != declared.hash) {
            let reason = "its copy of the database still opens with the former token";
            (Instant::now() < deadline).ok_or_else(|| K3sError::NotReady { host: server.host().into_owned(), role: Role::Server, reason: Some(reason.to_owned()) })?;
            sleep(PAUSE).await;
        }
        Ok(())
    }

    pub async fn uninstall(&self) -> Result<(), K3sError> { self.each(async |_, machine| self.remove(&machine).await).await }

    async fn remove(&self, machine: &Machine) -> Result<(), K3sError> {
        let Policy { deletes, grace, start, .. } = self.policy;
        let retained = [Data::Snapshots, Data::Volumes].into_iter().filter(|data| !deletes.contains(data)).collect();
        members::remove(machine, &retained, *grace, *start).await
    }
}

// --- [SCHEDULING]

impl Members<'_> {
    pub async fn drain(&self, node: &NodeName, cordon: Cordon) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        let registered = registered(&cluster, &name).await?;
        let is_schedulable = registered.spec.as_ref().is_none_or(|spec| spec.unschedulable != Some(true));
        if is_schedulable || Cordon::of(&registered).is_some_and(|former| former < cordon) {
            mark(&cluster, &name, Some(cordon)).await?;
        }
        NEVec::try_from_vec(cluster.drain(&name, &self.policy.drain).await?).map_or(Ok(()), |occupants| Err(K3sError::Occupied { node: node.clone(), occupants }))
    }

    pub async fn readmit(&self, node: &NodeName, cordon: Cordon) -> Result<(), K3sError> {
        let (cluster, name) = (self.connect().await?, node.to_string());
        cluster.return_to_service(&name).await?;
        if Cordon::of(&registered(&cluster, &name).await?) == Some(cordon) {
            mark(&cluster, &name, None).await?;
        }
        Ok(())
    }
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

fn unreached(node: &NodeName) -> K3sError { K3sError::Unreached { node: node.clone() } }
