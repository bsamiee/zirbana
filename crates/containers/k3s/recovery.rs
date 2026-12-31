use core::fmt;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::future::join_all;
use itertools::Itertools;
use k8s_openapi::api::core::v1::{PersistentVolume, Secret};
use kube::api::DeleteParams;
use kube::{Api, ResourceExt};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zirbana_kubernetes::KubernetesError;
use zirbana_machine::Machine;

use crate::configuration::{NodeName, Phase, Role, Token};
use crate::convergence::{Approval, Members, PAUSE, list, unreached};
use crate::errors::K3sError;
use crate::members::{self, BINARY, Database, Host, SNAPSHOTS};
use crate::membership::{Reason, Step, Topology};
use crate::snapshots::{self, Integrity, Snapshot, Storage};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(tag = "stage", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Stage {
    #[display("read snapshot `{}`", snapshot.name)]
    Checking { snapshot: Snapshot },
    #[display("end K3s and its pods on every host")]
    Stopping { first: NodeName, snapshot: Snapshot },
    #[display("restore snapshot `{}` on `{first}`", snapshot.name)]
    Restoring { first: NodeName, snapshot: Snapshot },
    #[display("clear the databases that the one of `{first}` replaces")]
    Clearing { first: NodeName },
    #[display("start the restored cluster with one server")]
    Starting,
    #[display("bring every member back, and delete the nodes that are gone")]
    Rejoining,
    #[display("start K3s again where it was ended")]
    Resuming,
}

impl From<Snapshot> for Stage {
    fn from(snapshot: Snapshot) -> Self { Self::Checking { snapshot } }
}

impl Stage {
    pub const fn undo(&self) -> Undo {
        match self {
            Self::Checking { .. } => Undo::Nothing,
            Self::Stopping { .. } => Undo::Stage(Self::Resuming),
            Self::Restoring { .. } | Self::Clearing { .. } | Self::Starting | Self::Rejoining | Self::Resuming => Undo::Irreversible,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo {
    Stage(Stage),
    Nothing,
    Irreversible,
}

// --- [OUTCOME]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    pub claim: Option<(String, String)>,
}

impl From<PersistentVolume> for Volume {
    fn from(volume: PersistentVolume) -> Self {
        let name = volume.name_any();
        Self { name, claim: volume.spec.and_then(|spec| spec.claim_ref).and_then(|claim| claim.namespace.zip(claim.name)) }
    }
}

impl fmt::Display for Volume {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.claim {
            Some((namespace, claim)) => write!(output, "`{}` (claim `{claim}` in `{namespace}`)", self.name),
            None => write!(output, "`{}`", self.name),
        }
    }
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Outcome {
    #[display("the cluster is back{}{}", if volumes.is_empty() { "" } else { ". A snapshot has no data of volumes, so restore these separately: " }, volumes.iter().format(", "))]
    Recovered { volumes: Vec<Volume> },
    #[display("nothing was restored, and K3s runs again where it did")]
    Undone,
    #[display("the recovery waits: {_0}")]
    Waiting(Reason),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Members<'_> {
    // --- [PROCEDURE]

    pub async fn recover<Saving, Answer: Approval>(
        &self,
        from: Stage,
        token: &Token,
        within: Duration,
        save: impl Fn(Stage) -> Saving,
        before: impl AsyncFn(&Step) -> Answer,
    ) -> Result<Outcome, Answer::Error>
    where
        Saving: Future<Output = Result<(), Answer::Error>>,
    {
        let deadline = Instant::now() + within;
        let (mut stage, mut first_failure, mut fenced) = (from, None::<K3sError>, self.fenced.clone());
        save(stage.clone()).await?;
        loop {
            if let Stage::Restoring { first, .. } | Stage::Clearing { first } = &stage {
                fenced.remove(first);
            }
            let policy = self.policy.until(deadline);
            let advanced = Members { fenced: &fenced, policy: &policy, ..*self }.advance(stage.clone(), token).await;
            let next = match (advanced, stage.undo()) {
                (Ok(ControlFlow::Continue(Stage::Rejoining)), _) if stage == Stage::Rejoining => break,
                (Ok(ControlFlow::Continue(next)), _) => next,
                (Ok(ControlFlow::Break(Outcome::Waiting(reason))), _) if reason.is_transient() && Instant::now() < deadline => {
                    sleep(PAUSE).await;
                    continue;
                }
                (Ok(ControlFlow::Break(outcome)), _) => return first_failure.map_or(Ok(outcome), |failure| Err(failure.into())),
                (Err(failure), Undo::Irreversible) if failure.is_silence() && Instant::now() < deadline => {
                    sleep(PAUSE).await;
                    continue;
                }
                (Err(failure), Undo::Stage(undoing)) if first_failure.is_none() => {
                    first_failure = Some(failure);
                    undoing
                }
                (Err(failure), _) => return Err(first_failure.unwrap_or(failure).into()),
            };
            if next != stage {
                save(next.clone()).await?;
            }
            stage = next;
        }
        let policy = self.policy.until(deadline);
        let members = Members { fenced: &fenced, policy: &policy, ..*self };
        if let Err(reason) = members.converge(deadline.saturating_duration_since(Instant::now()), before).await? {
            return Ok(Outcome::Waiting(reason));
        }
        loop {
            match members.volumes().await {
                Ok(volumes) => break Ok(Outcome::Recovered { volumes }),
                Err(failure) if failure.is_silence() && Instant::now() < deadline => sleep(PAUSE).await,
                Err(failure) => break Err(failure.into()),
            }
        }
    }

    async fn advance(&self, stage: Stage, token: &Token) -> Result<ControlFlow<Outcome, Stage>, K3sError> {
        let unproven = self.topology.members.iter().map(|member| &member.node.name).find(|node| !self.machines.contains_key(*node) && !self.fenced.contains(*node));
        match (unproven, stage) {
            (Some(node), _) => Ok(ControlFlow::Break(Outcome::Waiting(Reason::Unfenced(node.clone())))),
            (None, Stage::Checking { snapshot }) => self.check(snapshot, token).await,
            (None, Stage::Stopping { first, snapshot }) => {
                self.each(async |_, machine| members::halt(&machine, self.policy.grace).await.map(drop)).await?;
                Ok(ControlFlow::Continue(Stage::Restoring { first, snapshot }))
            }
            (None, Stage::Restoring { first, snapshot }) => {
                self.restore(&first, &snapshot, token).await?;
                Ok(ControlFlow::Continue(Stage::Clearing { first }))
            }
            (None, Stage::Clearing { first }) => {
                self.each(async |node, machine| self.clear(&first, node, &machine).await).await?;
                Ok(ControlFlow::Continue(Stage::Starting))
            }
            (None, Stage::Starting) => {
                let observation = self.observe().await?;
                match (&observation.control_plane, self.topology.next(&observation, self.fenced)) {
                    (Ok(_), _) => self.forget_passwords().await.map(|()| ControlFlow::Continue(Stage::Rejoining)),
                    (Err(_), Step::Run(command)) => self.run(command).await.map(|()| ControlFlow::Continue(Stage::Starting)),
                    (Err(_), Step::Wait(reason)) => Ok(ControlFlow::Break(Outcome::Waiting(reason))),
                    (Err(_), Step::Settled) => Ok(ControlFlow::Continue(Stage::Starting)),
                }
            }
            (None, Stage::Rejoining) => Ok(ControlFlow::Continue(Stage::Rejoining)),
            (None, Stage::Resuming) => {
                let resume = async |_: &NodeName, machine: Machine| match Host::observe(&machine).await? {
                    Some(host) => members::resume(&machine, &host, self.policy.start).await,
                    None => Ok(()),
                };
                self.each(resume).await?;
                Ok(ControlFlow::Break(Outcome::Undone))
            }
        }
    }

    // --- [COMMANDS]

    async fn check(&self, snapshot: Snapshot, token: &Token) -> Result<ControlFlow<Outcome, Stage>, K3sError> {
        snapshot.opens_with(token)?;
        let hosts = self.machines.keys().map(async |node| Ok::<_, K3sError>((node, Host::observe(&self.reach(node).await?).await?)));
        let hosts = join_all(hosts).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let unproven = hosts.iter().find(|(node, host)| host.is_none() && self.topology.role(node).is_some() && !self.fenced.contains(**node));
        let servers = self.topology.servers().filter(|node| hosts.get(node).is_some_and(|host| host.as_ref().is_none_or(|host| host.role == Role::Server)));
        match unproven {
            Some((node, _)) => Ok(ControlFlow::Break(Outcome::Waiting(Reason::Unfenced((*node).clone())))),
            None => Ok(ControlFlow::Continue(Stage::Stopping { first: self.locate(&servers.collect::<Vec<_>>(), &snapshot, token).await?, snapshot })),
        }
    }

    async fn locate(&self, servers: &[&NodeName], snapshot: &Snapshot, token: &Token) -> Result<NodeName, K3sError> {
        let check = async |node: &NodeName| snapshots::check(&self.reach(node).await?, &snapshot.name, token).await;
        let copies = join_all(servers.iter().map(async |&node| Ok::<_, K3sError>((node, check(node).await?)))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let copy = |integrity| copies.iter().find(|(_, copy)| *copy == integrity).map(|(node, _)| (*node).clone());
        let storage = self.topology.cluster.snapshots.as_ref();
        let bucket = storage.filter(|storage| snapshot.complete().any(|copy| *copy == Storage::Bucket(storage.address(&snapshot.name))));
        let damaged = |node: &NodeName| K3sError::Damaged { host: node.to_string(), name: snapshot.name.clone() };
        match (copy(Integrity::Whole), bucket.zip(servers.first())) {
            (Some(node), _) => Ok(node),
            (None, Some((storage, &node))) => {
                storage.fetch(&self.reach(node).await?, &snapshot.name, self.policy.start).await?;
                match check(node).await? {
                    Integrity::Whole => Ok(node.clone()),
                    Integrity::Absent | Integrity::Damaged => Err(damaged(node)),
                }
            }
            (None, None) => Err(copy(Integrity::Damaged).map_or_else(|| K3sError::OutOfReach { name: snapshot.name.clone() }, |node| damaged(&node))),
        }
    }

    async fn restore(&self, first: &NodeName, snapshot: &Snapshot, token: &Token) -> Result<(), K3sError> {
        snapshot.opens_with(token)?;
        let server = self.topology.member(first).ok_or_else(|| unreached(first))?;
        let machine = self.reach(first).await?.root();
        if let Some(Host { database: Database::Tombstone, .. }) = Host::observe(&machine).await? {
            members::clear(&machine).await?;
        }
        server.install(&machine, &self.topology.release, token, &Phase::Voting, self.policy.start).await?;
        let (limit, path) = (self.policy.start.as_secs().max(1).to_string(), format!("--cluster-reset-restore-path={SNAPSHOTS}/{}", snapshot.name));
        machine.exec(["timeout", &limit, BINARY, "server", "--cluster-reset", "--etcd-s3=false", &path]).await?;
        match Host::observe(&machine).await?.map(|host| host.database) {
            Some(Database::Reset(_)) => Ok(()),
            Some(Database::None | Database::Initialized(_) | Database::Tombstone) | None => Err(K3sError::Damaged { host: machine.host().into_owned(), name: snapshot.name.clone() }),
        }
    }

    async fn clear(&self, first: &NodeName, node: &NodeName, machine: &Machine) -> Result<(), K3sError> {
        let Topology { release, cluster, .. } = self.topology;
        match (self.topology.member(node), Host::observe(machine).await?) {
            _ if node == first => Ok(()),
            (Some(agent), Some(host)) if [agent.role, host.role] == [Role::Agent; 2] && !self.topology.is_current(node, &host) =>
                agent.install(machine, release, &cluster.token, &host.phase, self.policy.start).await,
            _ => members::clear(machine).await,
        }
    }

    async fn forget_passwords(&self) -> Result<(), K3sError> {
        let secrets = Api::<Secret>::namespaced(self.connect().await?.api().clone(), "kube-system");
        let deletions = self.machines.keys().map(async |node| secrets.delete_opt(&format!("{node}.node-password.k3s"), &DeleteParams::default()).await.map(drop));
        Ok(join_all(deletions).await.into_iter().collect::<Result<(), _>>().map_err(KubernetesError::from)?)
    }

    async fn volumes(&self) -> Result<Vec<Volume>, K3sError> {
        let volumes = list::<PersistentVolume>(&self.connect().await?).await?;
        Ok(volumes.into_iter().map(Volume::from).collect())
    }
}
