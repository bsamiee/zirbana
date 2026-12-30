use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zirbana::cluster::{Cluster, Distribution};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::tasks::{Attempt, Progress};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_provisioning::execution::Step;

use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::selection::Inputs;
use super::{Difference, Removing, Selection};
use crate::DeploymentError;
use crate::clusters::service_name;
use crate::errors::both;
use crate::state::Snapshot;
use crate::state::volumes::{NamedStorage, VolumeEntry};
use crate::state::work::Infrastructure;
use crate::state::work::routes::Publication;
use crate::state::work::workloads::TaskRun;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgramRemoval {
    pub owner: Option<Address>,
    pub program: Running,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Running {
    #[display("end it and its {copies} copies")]
    Version { copies: u32 },
    #[display("remove it ({progress})")]
    Task { uid: String, progress: String },
}

impl ProgramRemoval {
    pub(super) fn is_confirmed(&self, found: &Self) -> bool {
        self.owner == found.owner
            && match (&self.program, &found.program) {
                (Running::Version { .. }, Running::Version { .. }) => true,
                (Running::Task { uid, .. }, Running::Task { uid: current, .. }) => uid == current,
                (Running::Version { .. } | Running::Task { .. }, _) => false,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("delete claim {name} in {cluster}, and its data unless its storage class keeps it")]
pub struct VolumeClaimRemoval {
    pub cluster: Id<{ Kind::Cluster }>,
    pub name: String,
    pub uid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ClusterRemoval {
    #[display("delete namespace {_0}")]
    Namespace(String),
    #[display("remove K3s from {}, with everything in the cluster", _0.iter().format(", "))]
    Installation(BTreeSet<Id<{ Kind::Machine }>>),
    #[display("forget it, and leave its namespace to whoever made that")]
    Named,
    #[display("forget it, as it does not answer{}", if _0.is_empty() { String::new() } else { format!(". What is there stays, and nothing removes it later: {}", _0.iter().format(", ")) })]
    Lost(BTreeSet<Address>),
}

impl ClusterRemoval {
    pub(super) const fn is_forgotten(&self) -> bool { matches!(self, Self::Named | Self::Lost(_)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

impl Inputs<'_> {
    fn reachable(&self, state: &Snapshot) -> BTreeMap<Id<{ Kind::Cluster }>, Cluster> {
        let known = self.recorded.clusters.iter().map(|cluster| (cluster.id.clone(), cluster.clone()));
        known.filter(|(id, _)| state.record(&id.into()).is_some_and(|record| !record.is_vacant())).collect()
    }

    pub(super) async fn programs(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> (Vec<(Target, Effect)>, Vec<Outcome>) {
        let clusters = self.reachable(state);
        let reading = stream::iter(clusters.values()).map(async |cluster| {
            let connections = self.operator.connections(self.named);
            let reviewed = async {
                let namespace = connections.namespace(cluster, None).await?;
                self.review(state, selection, &cluster.id, &namespace).await
            };
            (cluster, reviewed.await)
        });
        let read = reading
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(|(cluster, reviewed)| reviewed.unwrap_or_else(|error| (Vec::new(), vec![Outcome::unavailable(Address::from(&cluster.id), error)])));
        let (removals, kept): (Vec<_>, Vec<_>) = read.unzip();
        (removals.into_iter().flatten().collect(), kept.into_iter().flatten().collect())
    }

    async fn review(&self, state: &Snapshot, selection: &Selection, cluster: &Id<{ Kind::Cluster }>, namespace: &Namespace) -> Result<(Vec<(Target, Effect)>, Vec<Outcome>), DeploymentError> {
        let (versions, tasks) = tokio::join!(namespace.versions(), namespace.tasks());
        let (versions, tasks) = both(versions.map_err(DeploymentError::from), tasks.map_err(DeploymentError::from))?;
        let on = ComputeTarget::from(cluster.clone());
        let placed = self.placed.iter().flat_map(|placed| &placed.processes).map(|run| Address::from(&run.process));
        let recorded = state.replicas.keys().cloned().chain(state.records.keys().filter(|address| address.kind() == Kind::Process).cloned());
        let known = placed.chain(recorded).filter_map(|process| Some((service_name(&ProcessReference::try_from(&process).ok()?), process))).collect::<BTreeMap<_, _>>();
        let attempts = state.records.iter().filter_map(|(task, record)| Some((TaskRun::latest(record).filter(|run| run.target.as_ref() == Some(&on))?.id, task.clone()))).collect::<BTreeMap<_, _>>();
        let versions = versions.into_iter().map(|rollout| {
            let removal = ProgramRemoval { owner: known.get(rollout.version.program()).cloned(), program: Running::Version { copies: rollout.copies } };
            (rollout.version.name().to_owned(), removal)
        });
        let tasks = tasks.into_iter().map(|(task, progress)| {
            let Attempt { name, uid } = task.attempt();
            let owner = attempts.get(&task.attempt().to_string()).or_else(|| known.iter().find(|(program, _)| name.starts_with(program.as_str())).map(|(_, owner)| owner)).cloned();
            (name.clone(), ProgramRemoval { owner, program: Running::Task { uid: uid.clone(), progress: progress.to_string() } })
        });
        let stands = |owner: &Address| !selection.is_whole() && self.declares(owner);
        Ok(versions.chain(tasks).partition_map(|(name, removal)| {
            let target = Target::Program { cluster: cluster.clone(), name };
            match &removal.owner {
                Some(owner) if let Some(reason) = self.protection(state, owner) => Either::Right(Outcome::kept(target, reason)),
                Some(owner) if stands(owner) => Either::Right(Outcome::kept(target, Reason::Declared)),
                Some(_) | None => Either::Left((target, Effect::Program(removal))),
            }
        }))
    }

    pub(super) async fn namespaces(&self, state: &Snapshot, kept: &[Outcome]) -> Vec<Result<(Target, Effect), Outcome>> {
        let clusters = self.reachable(state).into_values().filter(|cluster| matches!(cluster.distribution, Distribution::Kubernetes(_)));
        let reading = clusters.map(async |cluster| {
            let address = Address::from(&cluster.id);
            let standing =
                kept.iter().filter_map(|outcome| if let Target::Program { cluster: on, name } = &outcome.target { (*on == cluster.id).then(|| name.clone()) } else { None }).collect::<BTreeSet<_>>();
            let unread = kept.iter().any(|outcome| outcome.target == Target::Resource(address.clone()));
            match self.cluster(state, &address, &BTreeSet::new()).await {
                _ if unread => None,
                Ok(Ok(_)) if !standing.is_empty() => Some(Err(Outcome::kept(address, Reason::Attached(standing)))),
                Ok(Ok(effect)) => Some(Ok((address.into(), effect))),
                Ok(Err(reason)) => Some(Err(Outcome::kept(address, reason))),
                Err(error) => Some(Err(Outcome::unavailable(address, error))),
            }
        });
        join_all(reading).await.into_iter().flatten().collect()
    }

    pub(super) async fn cluster(&self, state: &Snapshot, target: &Address, data: &BTreeSet<Address>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let Some(cluster) = self.reachable(state).into_values().find(|cluster| Address::from(&cluster.id) == *target) else { return Ok(Ok(Effect::Object(None))) };
        let holding = state.placed_in(&cluster.id).into_iter().filter(|held| held.kind() == Kind::Volume && !data.contains(held)).collect::<BTreeSet<_>>();
        if !holding.is_empty() {
            return Ok(Err(Reason::Data(holding)));
        }
        let members = cluster.members().cloned().collect::<BTreeSet<_>>();
        if !members.is_empty() {
            return Ok(Ok(Effect::Cluster(ClusterRemoval::Installation(members))));
        }
        let is_ours = cluster.namespace.is_none();
        let namespace = self.operator.connections(self.named).namespace(&cluster, None).await?;
        let found = namespace.observe().await?.filter(|status| is_ours && status.owner.as_ref() == Some(namespace.owner()));
        let others = OptionFuture::from(found.as_ref().map(|_| namespace.others())).await.transpose()?.unwrap_or_default();
        if !others.is_empty() {
            return Ok(Err(Reason::Attached(others.iter().map(ToString::to_string).collect())));
        }
        Ok(Ok(match found {
            Some(_) => Effect::Cluster(ClusterRemoval::Namespace(namespace.name().to_owned())),
            None if is_ours => Effect::Object(None),
            None => Effect::Cluster(ClusterRemoval::Named),
        }))
    }

    pub(super) fn lost(&self, state: &Snapshot, data: &BTreeSet<Address>, unread: &[Outcome]) -> BTreeMap<Address, BTreeSet<Address>> {
        let is_silent = |address: &Address| unread.iter().any(|outcome| outcome.target.resource() == Some(address) && matches!(outcome.settlement, Settlement::Unavailable(_)));
        let is_chosen = |held: &BTreeSet<Address>| held.iter().filter(|held| held.kind() == Kind::Volume).all(|volume| data.contains(volume));
        let former = self.reachable(state).into_values().filter(|cluster| cluster.k3s().is_none() && self.named.clusters.iter().all(|declared| declared.id != cluster.id));
        former.map(|cluster| (Address::from(&cluster.id), state.placed_in(&cluster.id))).filter(|(address, held)| data.contains(address) && is_silent(address) && is_chosen(held)).collect()
    }

    // --- [CLAIMS]

    pub(super) async fn claim(&self, state: &Snapshot, entry: VolumeEntry<'_>, leaving: &[(Target, Effect)]) -> Result<Option<Result<Effect, Reason>>, DeploymentError> {
        let Some((cluster, uid)) = in_cluster(entry) else { return Ok(None) };
        let namespace = self.operator.connections(&self.recorded).namespace_on(cluster, state, None).await?;
        let ends = |pod: &String| leaving.iter().any(|(target, _)| matches!(target, Target::Program { cluster: on, name } if on == cluster && pod.starts_with(name.as_str())));
        let users = namespace.consumers(entry.name()).await?.into_iter().filter(|pod| !ends(pod)).collect::<BTreeSet<_>>();
        let removal = VolumeClaimRemoval { cluster: cluster.clone(), name: entry.name().to_owned(), uid: uid.to_owned() };
        Ok(Some(if users.is_empty() { Ok(Effect::Claim(removal)) } else { Err(Reason::Attached(users)) }))
    }
}

fn in_cluster(entry: VolumeEntry<'_>) -> Option<(&Id<{ Kind::Cluster }>, &str)> {
    match &entry.named()?.1.storage {
        NamedStorage::Cluster { cluster, uid } => Some((cluster, uid)),
        NamedStorage::Machine { .. } | NamedStorage::Disk { .. } | NamedStorage::Shared { .. } => None,
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn end_programs(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        self.withdraw_traffic(step).await?;
        let ending = stream::iter(self.actions(&step.change.address)).map(async |(target, effect)| {
            let ended = self.end_program(step, target, effect).await;
            let settlement = ended.as_ref().map_or_else(Settlement::unavailable, Settlement::clone);
            self.settled.lock().insert(target.clone(), settlement);
            ended.map(drop).map_err(|error| error.during(format!("remove {target}")))
        });
        DeploymentError::all(ending.buffer_unordered(self.bound.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn withdraw_traffic(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, is_whole) = (self.claim.state(), self.plan.selection.is_whole());
        let ending = self.actions(&step.change.address).filter_map(|(target, effect)| match (target, effect) {
            (Target::Program { cluster, .. }, Effect::Program(ProgramRemoval { owner, .. })) => Some((cluster, owner.as_ref())),
            _ => None,
        });
        let ending = ending.collect::<BTreeSet<_>>();
        let clusters = ending.iter().map(|(cluster, _)| *cluster).collect::<BTreeSet<_>>();
        let led = clusters.into_iter().flat_map(|cluster| state.led_into(cluster).map(move |(workload, publication)| (cluster, workload, publication)));
        let leaving = led.filter(|(cluster, workload, _)| is_whole || ending.contains(&(*cluster, Some(workload))) && !self.inputs.declares(workload));
        for (cluster, workload, publication) in leaving.collect_vec() {
            let changing = publication.clusters.changes().and_then(|changes| changes.get(cluster)).into_iter().flat_map(|change| [&change.previous, &change.next]);
            let former = changing.chain(publication.clusters.routes(cluster)).cloned().collect::<Traffic>();
            let namespace = self.connections.namespace_on(cluster, &state, Some(self.claim)).await?;
            let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
            step.bounded(namespace.publish(&former, &Traffic::default(), deadline)).await??;
            let left = self.claim.state().publication(&workload).map(|current| Publication { clusters: current.clusters.clone().without(cluster), ..current.clone() });
            if let Some(left) = left {
                self.claim.record_publications(&BTreeMap::from([(workload, left)])).await?;
            }
        }
        Ok(())
    }

    async fn end_program(&self, step: &Step<'_, Infrastructure, DeploymentError>, target: &Target, effect: &Effect) -> Result<Settlement, DeploymentError> {
        let (Target::Program { cluster, name }, Effect::Program(ProgramRemoval { program, .. })) = (target, effect) else { return Err(self.plan.stale(Difference::Observed).into()) };
        if !self.found.contains_key(target) {
            return Ok(Settlement::Absent);
        }
        self.confirmed(target, effect)?;
        let namespace = self.connections.namespace_on(cluster, &self.claim.state(), Some(self.claim)).await?;
        let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
        let ending = async {
            match program {
                Running::Version { .. } => match namespace.versions().await?.into_iter().find(|rollout| rollout.version.name() == name) {
                    Some(rollout) => Ok::<_, DeploymentError>(rollout.version.end(deadline).await.map(|()| Settlement::Removed)?),
                    None => Ok(Settlement::Absent),
                },
                Running::Task { uid, .. } => {
                    let task = namespace.task(Attempt { name: name.clone(), uid: uid.clone() });
                    task.stop().await?;
                    while matches!(task.progress().await?, Progress::Running { .. } | Progress::Ending { .. }) {
                        sleep(POLL).await;
                    }
                    Ok(task.remove().await.map(|()| Settlement::Removed)?)
                }
            }
        };
        step.bounded(ending).await?
    }

    pub(super) async fn release_claim(&self, step: &Step<'_, Infrastructure, DeploymentError>, VolumeClaimRemoval { cluster, name, uid }: &VolumeClaimRemoval) -> Result<(), DeploymentError> {
        let namespace = self.connections.namespace_on(cluster, &self.claim.state(), Some(self.claim)).await?;
        let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
        let claim = Claim { name: name.clone(), access: AccessMode::ReadWriteOnce, storage: Storage::Provisioned { class: None, bytes: NonZero::<u64>::MIN } };
        Ok(step.bounded(namespace.delete_claim(&claim, uid, deadline)).await??)
    }
}

const ENDS_WITHIN: Duration = Duration::from_mins(60);
const POLL: Duration = Duration::from_secs(1);
