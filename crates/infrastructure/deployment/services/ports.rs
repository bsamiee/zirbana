use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::projects::plan::{self, Change, Plan, Progress, Run};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::{Outputs, Step};

use super::ServiceTarget;
use super::postgres::InstalledServer;
use crate::DeploymentError;
use crate::record::created;
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installing {
    pub(super) name: Name,
    pub(super) postgres: Option<(InstalledServer, Installation)>,
}

#[derive(Default)]
pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) instances: BTreeMap<Address, Installing>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operations {
    pub(crate) fn of(self, is_included: impl Fn(&Address) -> bool) -> Result<Self, DockerError> {
        let Self { plan, instances, units, unread } = self;
        Ok(Self {
            plan: plan.select(|resource| units.get(resource.name()).is_none_or(&is_included))?,
            instances: instances.into_iter().filter(|(address, _)| is_included(address)).collect(),
            units: units.into_iter().filter(|(_, owner)| is_included(owner)).collect(),
            unread: unread.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
        })
    }

    fn separated(self) -> Vec<(BTreeSet<Address>, Self)> {
        let Self { plan, mut instances, units, mut unread } = self;
        let parts = plan.separate(|resource| units.get(resource.name()).cloned());
        let started = parts.iter().flat_map(|(owners, _)| owners).collect::<BTreeSet<_>>();
        let idle = units.values().chain(unread.iter().map(|(owner, _)| owner)).filter(|owner| !started.contains(owner)).cloned().collect::<BTreeSet<_>>();
        let parts = parts.into_iter().chain(idle.into_iter().map(|owner| (BTreeSet::from([owner]), Plan::default())));
        let groups = parts.map(|(owners, part)| {
            let operations = Self {
                plan: part,
                instances: instances.extract_if(.., |address, _| owners.contains(address)).collect(),
                units: units.clone(),
                unread: unread.extract_if(.., |(owner, _)| owners.contains(owner)).collect(),
            };
            (owners, operations)
        });
        groups.collect()
    }
}

// --- [EXECUTION]

pub(crate) async fn start(
    docker: &Docker,
    project: &Project,
    bound: NonZero<usize>,
    refused: &BTreeSet<NonZero<u16>>,
    prepare: impl AsyncFn(&BTreeSet<NonZero<u16>>, Option<&BTreeSet<Address>>) -> Result<Operations, DeploymentError>,
    claim: &Claim,
    step: &Step<'_, Address, DeploymentError>,
) -> Result<(), DeploymentError> {
    let prepared = prepare(refused, None).await?;
    let is_changing = |action: &plan::Step| !matches!(action.change, Change::Keep { update: None, run: None | Some(Run::Probe), .. });
    if prepared.plan.steps.iter().any(is_changing) {
        claim.require_current().await?;
    }
    let started = join_all(prepared.separated().into_iter().map(async |(owners, mut operations)| {
        let mut taken = refused.clone();
        let Progress { failed, withheld, .. } = loop {
            let progress = docker.advance_plan(project, core::mem::take(&mut operations.plan), bound).await;
            let occupied = progress.failed.iter().map(|(_, error)| match error {
                DockerError::PortAllocated { port, .. } if !taken.contains(port) => Some(*port),
                _ => None,
            });
            let occupied = occupied.collect::<Option<BTreeSet<_>>>().unwrap_or_default();
            let state = claim.state();
            let holders = state.services.instances.iter().filter(|(_, held)| held.ports.values().any(|port| occupied.contains(port)));
            let mut redrawn = holders.map(|(name, held)| held.address(name)).collect::<BTreeSet<_>>();
            if redrawn.is_empty() {
                break progress;
            }
            redrawn.extend(owners.iter().cloned());
            taken.extend(occupied);
            operations = prepare(&taken, Some(&redrawn)).await?.separated().into_iter().find(|(others, _)| !others.is_disjoint(&owners)).map_or_default(|(_, group)| group);
        };
        let left = withheld.into_iter().map(|(resource, needs)| {
            let reason = format!("{resource} stays as it was, as it needs {}", needs.iter().format(", "));
            (resource, DeploymentError::Reported(reason))
        });
        let stopped = failed.into_iter().map(|(resource, error)| (resource, error.into())).chain(left);
        let unstarted = stopped.map(|(resource, error)| (operations.units.get(resource.name()).cloned(), [error]));
        let unread = operations.unread.into_iter().map(|(owner, error)| (Some(owner), [error]));
        let mut failures = grouped::<_, _, Vec<DeploymentError>>(unstarted.chain(unread));
        let recording = stream::iter(operations.instances).map(async |(address, instance)| {
            let owner = Some(address);
            let recorded = instance.record(docker, project, bound, claim, !failures.contains_key(&owner)).await;
            Ok::<_, DeploymentError>((owner, DeploymentError::contained(recorded)?.err()))
        });
        let recorded = recording.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
        recorded.into_iter().for_each(|(owner, error)| failures.entry(owner).or_default().extend(error));
        owners.iter().for_each(|address| settle(step, address, DeploymentError::all(failures.remove(&Some(address.clone())).unwrap_or_default())));
        DeploymentError::all(failures.into_values().flatten())
    }));
    DeploymentError::all(started.await.into_iter().filter_map(Result::err))
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &Step<'_, Address, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) { step.settle_part(&part(owner), result.map(|()| Outputs::default())); }

// --- [RECORDS]

impl Installing {
    async fn record(self, docker: &Docker, project: &Project, bound: NonZero<usize>, claim: &Claim, is_started: bool) -> Result<(), DeploymentError> {
        let Self { name, postgres } = self;
        let (state, unit) = (claim.state(), project.container_name(&name));
        let stored = state.services.stored(&name)?;
        if stored.instance.volume_created_at.is_none() {
            let created = docker.volume(&unit).await?.as_ref().and_then(created);
            let keeping = claim.update(|next| {
                next.services.instances.entry(name.clone()).and_modify(|held| held.volume_created_at = created);
                Ok::<_, DeploymentError>(())
            });
            keeping.await?;
        }
        let Some((server, installation)) = postgres.filter(|_| is_started) else { return Ok(()) };
        ServiceTarget { docker, project, stored, bound }.postgres()?.reload(&server.configuration()).await?;
        let system = match stored.instance.system_identifier {
            Some(_) if stored.instance.postgres.as_deref() == Some(&installation) => return Ok(()),
            Some(system) => system,
            None => docker::identity(docker, &unit, "postgres").await?.system,
        };
        let keeping = claim.update(|next| {
            next.services.instances.entry(name.clone()).and_modify(|held| (held.postgres, held.system_identifier) = (Some(Box::new(installation)), Some(system)));
            Ok(())
        });
        keeping.await
    }
}
