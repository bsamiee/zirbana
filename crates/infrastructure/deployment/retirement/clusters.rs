use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use tokio::time::{Instant, sleep};
use zirbana::cluster::{Cluster, Distribution};
use zirbana::reference::{Address, Id, Kind};
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::tasks::{Attempt, Progress};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_provisioning::execution::Step;
use zirbana_reverse_proxy::traefik::RouteState;

use super::Removing;
use super::report::{Effect, Forgotten, Outcome, Program, ProgramRemoval, Reason, Settlement, Target};
use super::selection::Survey;
use crate::DeploymentError;
use crate::clusters::namespaces::{ProgramTask, Programs};
use crate::host::each;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::routes::Publication;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

impl Survey<'_> {
    fn reachable(&self) -> impl Iterator<Item = &Cluster> { self.recorded.clusters.iter().filter(|cluster| self.state.record(&(&cluster.id).into()).is_some_and(|record| !record.is_vacant())) }

    pub(super) async fn programs(&self) -> (Vec<ProgramRemoval>, Vec<Outcome>) {
        let read = each(self.reachable(), self.operator.run.parallel, async |cluster| {
            self.review(&cluster.id).await.unwrap_or_else(|error| (Vec::new(), vec![Outcome { target: Address::from(&cluster.id).into(), settlement: error.into() }]))
        });
        let (removals, kept): (Vec<_>, Vec<_>) = read.await.into_iter().unzip();
        (removals.into_iter().flatten().collect(), kept.into_iter().flatten().collect())
    }

    async fn review(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<(Vec<ProgramRemoval>, Vec<Outcome>), DeploymentError> {
        let Programs { versions, tasks, .. } = self.operator.programs_in(cluster, self.state).await?;
        let removal = |owner, name, program| ProgramRemoval { cluster: cluster.clone(), name, owner, program };
        let versions = versions.into_iter().map(|(owner, rollout)| removal(owner, rollout.version.name().to_owned(), Program::Version { copies: rollout.copies }));
        let tasks = tasks.into_iter().map(|ProgramTask { process, attempt: Attempt { name, uid }, progress, .. }| removal(process, name, Program::Task { uid, progress: progress.to_string() }));
        Ok(versions.chain(tasks).partition_map(|removal| match &removal.owner {
            Some(owner) if let Some(reason) = self.protection(owner) => Either::Right(Outcome::kept(removal.target(), reason)),
            Some(owner) if !self.selection.is_whole() && self.declares(owner) => Either::Right(Outcome::kept(removal.target(), Reason::Declared)),
            Some(_) | None => Either::Left(removal),
        }))
    }

    pub(super) async fn namespaces(&self, kept: &[Outcome]) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let clusters = self.reachable().filter(|cluster| self.selection.is_whole() && matches!(cluster.distribution, Distribution::Kubernetes(_)));
        let clusters = clusters.map(|cluster| (&cluster.id, Address::from(&cluster.id))).filter(|(_, address)| !kept.iter().any(|outcome| outcome.target.resource() == Some(address)));
        let reading = clusters.map(async |(cluster, address)| {
            let standing = kept.iter().filter_map(|outcome| match &outcome.target {
                Target::Program { cluster: on, name } if on == cluster => Some(name.clone()),
                Target::Program { .. } | Target::Resource(_) | Target::Container { .. } | Target::Network { .. } | Target::Volume { .. } => None,
            });
            let (standing, removal) = (standing.collect::<BTreeSet<_>>(), self.cluster(&address).await);
            let judged = removal.and_then(|effect| standing.is_empty().then_some(effect).ok_or_else(|| Reason::Attached(standing).into()));
            (address, judged)
        });
        join_all(reading).await
    }

    pub(super) async fn cluster(&self, target: &Address) -> Result<Effect, DeploymentError> {
        let Some(cluster) = self.reachable().find(|cluster| Address::from(&cluster.id) == *target) else { return Ok(Effect::Object(None)) };
        let holding = self.state.placed_in(&cluster.id).into_iter().filter(|held| held.kind() == Kind::Volume && !self.is_chosen(held)).collect::<BTreeSet<_>>();
        holding.is_empty().ok_or(Reason::Data(holding))?;
        let members = cluster.members().cloned().collect::<BTreeSet<_>>();
        if !members.is_empty() {
            return Ok(Effect::Object(Some(format!("K3s on {}, with everything in the cluster", members.iter().format(", ")))));
        }
        let is_ours = cluster.namespace.is_none();
        let namespace = self.operator.namespace(&cluster.id, self.state).await?;
        let found = namespace.observe().await?.filter(|status| is_ours && status.owner.as_ref() == Some(namespace.owner()));
        let others = OptionFuture::from(found.as_ref().map(|_| namespace.others())).await.transpose()?.unwrap_or_default();
        others.is_empty().ok_or_else(|| Reason::Attached(others.iter().map(ToString::to_string).collect()))?;
        Ok(match found {
            Some(_) => Effect::Object(Some(format!("namespace {}", namespace.name()))),
            None if is_ours => Effect::Object(None),
            None => Effect::Forgotten(Forgotten::Namespace),
        })
    }

    pub(super) fn lost(&self, unread: &[Outcome]) -> BTreeMap<Address, BTreeSet<Address>> {
        let is_silent = |address: &Address| unread.iter().any(|outcome| outcome.target.resource() == Some(address) && matches!(outcome.settlement, Settlement::Unavailable(_)));
        let is_chosen = |held: &BTreeSet<Address>| held.iter().filter(|held| held.kind() == Kind::Volume).all(|volume| self.is_chosen(volume));
        let former = self.reachable().filter(|cluster| cluster.k3s().is_none() && self.operator.find::<Cluster>(&cluster.id).is_none());
        former.map(|cluster| (Address::from(&cluster.id), self.state.placed_in(&cluster.id))).filter(|(address, held)| self.is_chosen(address) && is_silent(address) && is_chosen(held)).collect()
    }

    pub(super) async fn claim(&self, entry: VolumeEntry<'_>, ending: &[ProgramRemoval]) -> Result<Option<Effect>, DeploymentError> {
        let Some((cluster, uid)) = entry.named().and_then(|(_, volume)| volume.claim()) else { return Ok(None) };
        let namespace = self.as_recorded().namespace(cluster, self.state).await?;
        let ends = |pod: &String| ending.iter().any(|program| program.cluster == *cluster && pod.starts_with(program.name.as_str()));
        let users = namespace.consumers(entry.name()).await?.into_iter().filter(|pod| !ends(pod)).collect::<BTreeSet<_>>();
        users.is_empty().ok_or(Reason::Attached(users))?;
        Ok(Some(Effect::Claim { cluster: cluster.clone(), name: entry.name().to_owned(), uid: uid.to_owned() }))
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn end_programs(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let ending = self.plan.removals.programs.iter().filter(|program| program.step() == step.change.address).collect::<Vec<_>>();
        self.withdraw_traffic(step, &ending).await?;
        let found = self.found.targets();
        let ended = each(ending, self.claimed.run.parallel, async |program: &ProgramRemoval| {
            let target = program.target();
            let ended = OptionFuture::from(found.contains(&target).then(|| self.end_program(step, program))).await;
            self.settle(target, ended.unwrap_or(Ok(Settlement::Absent)))
        });
        DeploymentError::all(ended.await.into_iter().filter_map(Result::err))
    }

    async fn withdraw_traffic(&self, step: &Step<'_, Infrastructure, DeploymentError>, ending: &[&ProgramRemoval]) -> Result<(), DeploymentError> {
        let Some(cluster) = ending.first().map(|program| &program.cluster) else { return Ok(()) };
        let owners = ending.iter().filter_map(|program| program.owner.as_ref()).collect::<BTreeSet<_>>();
        let state = self.claimed.state();
        let is_leaving = |workload: &Address| self.plan.selection.is_whole() || owners.contains(workload) && !self.inputs.declares(workload);
        for (workload, publication) in state.led_into(cluster).filter(|(workload, _)| is_leaving(workload)).collect_vec() {
            let RouteState { serving, next, former } = &publication.clusters;
            let former = [serving, next, former].into_iter().filter_map(|side| side.get(cluster)).cloned().collect::<Traffic>();
            let namespace = self.claimed.namespace(cluster).await?;
            let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
            step.bounded(namespace.publish(&former, &Traffic::default(), deadline)).await??;
            let left = self.claimed.state().publication(&workload).map(|current| Publication { clusters: current.clusters.clone().filter(|known| known != cluster), ..current.clone() });
            if let Some(left) = left {
                self.claimed.claim.record_publications(&BTreeMap::from([(workload, left)])).await?;
            }
        }
        Ok(())
    }

    async fn end_program(&self, step: &Step<'_, Infrastructure, DeploymentError>, ProgramRemoval { cluster, name, program, .. }: &ProgramRemoval) -> Result<Settlement, DeploymentError> {
        let namespace = self.claimed.namespace(cluster).await?;
        let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
        let ending = async {
            match program {
                Program::Version { .. } => match namespace.versions().await?.into_iter().find(|rollout| rollout.version.name() == name) {
                    Some(rollout) => Ok::<_, DeploymentError>(rollout.version.end(deadline).await.map(|()| Settlement::Removed)?),
                    None => Ok(Settlement::Absent),
                },
                Program::Task { uid, .. } => {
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

    pub(super) async fn delete_claim(&self, step: &Step<'_, Infrastructure, DeploymentError>, cluster: &Id<{ Kind::Cluster }>, name: &str, uid: &str) -> Result<(), DeploymentError> {
        let namespace = self.claimed.namespace(cluster).await?;
        let deadline = Instant::now() + step.remaining()?.min(ENDS_WITHIN);
        let claim = Claim { name: name.to_owned(), access: AccessMode::ReadWriteOnce, storage: Storage::Provisioned { class: None, bytes: NonZero::<u64>::MIN } };
        Ok(step.bounded(namespace.delete_claim(&claim, uid, deadline)).await??)
    }
}

const ENDS_WITHIN: Duration = Duration::from_mins(60);
const POLL: Duration = Duration::from_secs(1);
