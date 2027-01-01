use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use tokio::time::Instant;
use zirbana::cluster::{Cluster, Distribution};
use zirbana::reference::{Address, Id, Kind};
use zirbana_kubernetes::tasks::Attempt;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_provisioning::execution::Step;
use zirbana_reverse_proxy::traefik::RouteState;

use super::Removing;
use super::report::{Effect, Forgotten, Outcome, Program, Reason, Removal, Settlement, Target};
use super::selection::Survey;
use crate::DeploymentError;
use crate::clusters::namespaces::{ProgramTask, Programs};
use crate::host::each;
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::routes::Publication;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Survey<'_> {
    pub(super) async fn programs(&self) -> Vec<(Target, Result<Effect, Settlement>)> {
        let read = each(self.reachable(), self.operator.run.parallel, async |cluster| {
            self.programs_of(&cluster.id).await.unwrap_or_else(|error| vec![(Address::from(&cluster.id).into(), Err(error.into()))])
        });
        read.await.concat()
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
        let found = namespace.observe().await?.filter(|status| is_ours && status.owner.as_ref() == Some(&namespace.owner));
        let others = OptionFuture::from(found.as_ref().map(|_| namespace.others())).await.transpose()?.unwrap_or_default();
        others.is_empty().ok_or_else(|| Reason::Attached(others.iter().map(ToString::to_string).collect()))?;
        Ok(match found {
            Some(_) => Effect::Object(Some(format!("namespace {}", namespace.name))),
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

    pub(super) async fn claim(&self, entry: VolumeEntry<'_>, leaving: &BTreeMap<Target, Effect>) -> Result<Option<Effect>, DeploymentError> {
        let Some((cluster, uid)) = entry.claim() else { return Ok(None) };
        let namespace = self.as_recorded().namespace(cluster, self.state).await?;
        let ends = |pod: &String| leaving.keys().any(|target| matches!(target, Target::Program { cluster: on, name } if on == cluster && pod.starts_with(name.as_str())));
        let users = namespace.consumers(entry.name()).await?.into_iter().filter(|pod| !ends(pod)).collect::<BTreeSet<_>>();
        users.is_empty().ok_or(Reason::Attached(users))?;
        Ok(Some(Effect::Claim { cluster: cluster.clone(), name: entry.name().to_owned(), uid: uid.to_owned() }))
    }

    fn reachable(&self) -> impl Iterator<Item = &Cluster> { self.recorded.clusters.iter().filter(|cluster| !self.state.is_vacant(&(&cluster.id).into())) }

    async fn programs_of(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<Vec<(Target, Result<Effect, Settlement>)>, DeploymentError> {
        let Programs { versions, tasks, .. } = self.operator.programs_in(cluster, self.state).await?;
        let versions = versions.into_iter().map(|(owner, rollout)| (owner, rollout.version.name, Program::Version { copies: rollout.copies }));
        let tasks = tasks.into_iter().map(|ProgramTask { process, attempt: Attempt { name, uid }, progress, .. }| (process, name, Program::Task { uid, progress: progress.to_string() }));
        let judged = versions.chain(tasks).map(|(owner, name, program)| {
            let declared = owner.as_ref().filter(|owner| self.declares(owner)).map(|_| Reason::Declared);
            let kept = owner.as_ref().and_then(|owner| self.protection(owner)).or(declared);
            (Target::Program { cluster: cluster.clone(), name }, kept.map_or(Ok(Effect::Program { owner, program }), |reason| Err(reason.into())))
        });
        Ok(judged.collect())
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    const ENDS_WITHIN: Duration = Duration::from_mins(60);

    pub(super) async fn end_programs(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let cluster = Id::<{ Kind::Cluster }>::try_from(&step.change.address.owner())?;
        self.withdraw_traffic(step, &cluster).await?;
        let ended = each(self.leaving(&step.change.address), self.claimed.run.parallel, async |removal| self.settle(&removal.target, self.end_program(step, &cluster, removal).await));
        DeploymentError::collected(ended.await)
    }

    pub(super) async fn delete_claim(&self, step: &Step<'_, Infrastructure, DeploymentError>, cluster: &Id<{ Kind::Cluster }>, name: &str, uid: &str) -> Result<(), DeploymentError> {
        let namespace = self.claimed.namespace(cluster).await?;
        let deadline = Instant::now() + step.remaining()?.min(Self::ENDS_WITHIN);
        Ok(step.bounded(namespace.delete_claim(name, uid, deadline)).await??)
    }

    async fn withdraw_traffic(&self, step: &Step<'_, Infrastructure, DeploymentError>, cluster: &Id<{ Kind::Cluster }>) -> Result<(), DeploymentError> {
        let owners = self.leaving(&step.change.address).filter_map(|removal| removal.effect.owner()).collect::<BTreeSet<_>>();
        let state = self.claimed.state();
        let is_leaving = |workload: &Address| self.plan.selection.is_whole() || owners.contains(workload) && !self.inputs.declares(workload);
        for (workload, publication) in state.led_into(cluster).filter(|(workload, _)| is_leaving(workload)).collect_vec() {
            let RouteState { serving, next, former } = &publication.clusters;
            let former = [serving, next, former].into_iter().filter_map(|side| side.get(cluster)).cloned().collect::<Traffic>();
            let namespace = self.claimed.namespace(cluster).await?;
            let deadline = Instant::now() + step.remaining()?.min(Self::ENDS_WITHIN);
            step.bounded(namespace.publish(&former, &Traffic::default(), deadline)).await??;
            let left = self.claimed.state().publication(&workload).map(|current| Publication { clusters: current.clusters.clone().filter(|known| known != cluster), ..current.clone() });
            if let Some(left) = left {
                self.claimed.claim.record_publications(&BTreeMap::from([(workload, left)])).await?;
            }
        }
        Ok(())
    }

    async fn end_program(&self, step: &Step<'_, Infrastructure, DeploymentError>, cluster: &Id<{ Kind::Cluster }>, Removal { target, effect, .. }: &Removal) -> Result<Settlement, DeploymentError> {
        let (Target::Program { name, .. }, Effect::Program { program, .. }) = (target, effect) else { return Err(self.plan.changed(target)) };
        let namespace = self.claimed.namespace(cluster).await?;
        let deadline = Instant::now() + step.remaining()?.min(Self::ENDS_WITHIN);
        let ending = async {
            match program {
                Program::Version { .. } => match namespace.versions().await?.into_iter().find(|rollout| rollout.version.name == *name) {
                    Some(rollout) => Ok::<_, DeploymentError>(rollout.version.end(deadline).await.map(|()| Settlement::Removed)?),
                    None => Ok(Settlement::Absent),
                },
                Program::Task { uid, .. } => {
                    let task = namespace.task(Attempt { name: name.clone(), uid: uid.clone() });
                    task.end(deadline).await?;
                    Ok(task.remove().await.map(|()| Settlement::Removed)?)
                }
            }
        };
        step.bounded(ending).await?
    }
}
