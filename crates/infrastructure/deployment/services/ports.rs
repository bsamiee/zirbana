use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::errors::Error;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::projects::plan::{Change, Plan, Progress, Resource, Run, Step};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::{PostgresError, docker};
use zirbana_provisioning::execution::{self as provisioning, Outputs};

use super::ServiceTarget;
use super::postgres::InstalledServer;
use crate::record::{Instance, Record, created};
use crate::state::Claim;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installing {
    pub(super) name: Name,
    pub(super) server: Option<InstalledServer>,
    pub(super) volume: Option<(String, Option<Installation>)>,
}

#[derive(Default)]
pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) instances: BTreeMap<Address, Installing>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

struct Group {
    names: BTreeSet<String>,
    owners: BTreeSet<Address>,
    steps: Vec<Step>,
}

impl Group {
    fn joined(self, other: Self) -> Self { Self { names: &self.names | &other.names, owners: &self.owners | &other.owners, steps: self.steps.into_iter().chain(other.steps).collect() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

const fn is_removal(step: &Step) -> bool { matches!(step.change, Change::Remove { .. }) }

const fn is_changing(step: &Step) -> bool { !matches!(step.change, Change::Keep { update: None, run: None | Some(Run::Probe), .. }) }

impl Operations {
    pub(crate) fn removals(self) -> Plan {
        let steps = self.plan.steps.into_iter().filter(is_removal).collect::<Vec<_>>();
        let leaving = steps.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        Plan { steps: steps.into_iter().map(|step| Step { needs: &step.needs & &leaving, ..step }).collect() }
    }

    pub(crate) fn without_removals(self) -> Self {
        let needed = self.plan.steps.iter().filter(|step| !is_removal(step)).flat_map(|step| step.needs.clone()).collect::<BTreeSet<_>>();
        let is_due = |step: &Step| !matches!(&step.change, Change::Remove { resource, .. } if !needed.contains(resource));
        Self { plan: Plan { steps: self.plan.steps.into_iter().filter(is_due).collect() }, ..self }
    }

    pub(crate) fn of(self, is_included: impl Fn(&Address) -> bool) -> Self {
        let Self { plan, instances, units, unread } = self;
        let is_kept = |step: &Step| step.change.resources().iter().filter_map(|resource| units.get(resource.name())).all(&is_included);
        Self {
            plan: Plan { steps: plan.steps.into_iter().filter(is_kept).collect() },
            instances: instances.into_iter().filter(|(address, _)| is_included(address)).collect(),
            units: units.into_iter().filter(|(_, owner)| is_included(owner)).collect(),
            unread: unread.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
        }
    }

    fn separated(self) -> (Plan, Vec<(BTreeSet<Address>, Self)>) {
        let Self { plan, mut instances, units, mut unread } = self;
        let (images, changing): (BTreeMap<_, _>, Vec<_>) = plan.steps.into_iter().partition_map(|step| match step.change {
            Change::Pull(image) => Either::Left((Resource::Image(image.reference.clone()), image)),
            change => Either::Right(Step { change, needs: step.needs }),
        });
        let (networks, changing): (Vec<_>, Vec<_>) = changing.into_iter().partition(|step| matches!(step.change, Change::CreateNetwork(_)));
        let created = networks.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        let grouped = changing.into_iter().fold(Vec::<Group>::new(), |groups, step| {
            let (needs, resources) = (&step.needs - &created, step.change.resources());
            let owners = resources.iter().filter_map(|resource| units.get(resource.name())).cloned().collect::<BTreeSet<_>>();
            let named = resources.iter().chain(needs.iter().filter(|need| !matches!(need, Resource::Image(_)))).map(ToString::to_string);
            let group = Group { names: named.chain(owners.iter().map(ToString::to_string)).collect(), owners, steps: vec![Step { needs, ..step }] };
            let (joining, apart): (Vec<_>, Vec<_>) = groups.into_iter().partition(|held| !held.names.is_disjoint(&group.names));
            apart.into_iter().chain([joining.into_iter().rev().fold(group, |later, earlier| earlier.joined(later))]).collect()
        });
        let started = grouped.iter().flat_map(|group| &group.owners).cloned().collect::<BTreeSet<_>>();
        let idle = units.values().chain(unread.iter().map(|(owner, _)| owner)).filter(|owner| !started.contains(owner)).cloned().collect::<BTreeSet<_>>();
        let separate = grouped.into_iter().map(|group| (group.owners, group.steps)).chain(idle.into_iter().map(|owner| (BTreeSet::from([owner]), Vec::new())));
        let groups = separate.map(|(owners, steps)| {
            let needed = steps.iter().flat_map(|step| &step.needs).collect::<BTreeSet<_>>();
            let pulled = images.iter().filter(|(resource, _)| needed.contains(resource)).map(|(_, image)| Step { change: Change::Pull(image.clone()), .. });
            let steps = pulled.collect::<Vec<_>>().into_iter().chain(steps).collect();
            let operations = Self {
                plan: Plan { steps },
                instances: instances.extract_if(.., |address, _| owners.contains(address)).collect(),
                units: units.iter().filter(|(_, owner)| owners.contains(owner)).map(|(unit, owner)| (unit.clone(), owner.clone())).collect(),
                unread: unread.extract_if(.., |(owner, _)| owners.contains(owner)).collect(),
            };
            (owners, operations)
        });
        let groups = groups.collect();
        (Plan { steps: networks }, groups)
    }
}

// --- [EXECUTION]

pub(crate) async fn start(
    docker: &Docker,
    project: &Project,
    bound: NonZero<usize>,
    refused: &BTreeSet<NonZero<u16>>,
    prepare: impl AsyncFn(&BTreeSet<NonZero<u16>>, Option<&BTreeSet<Address>>) -> Result<(Record, Operations), DeploymentError>,
    claim: &Claim,
    step: &provisioning::Step<'_, Address, DeploymentError>,
) -> Result<(), DeploymentError> {
    let (drawn, planned) = prepare(refused, None).await?;
    let (networks, groups) = planned.separated();
    docker.apply_plan(project, networks, bound).await?;
    let (drawn, prepare) = (&drawn, &prepare);
    let started = join_all(groups.into_iter().map(async |(owners, mut operations)| {
        let (mut held, mut taken) = (drawn.clone(), refused.clone());
        let (changed, progress) = loop {
            let changed = operations.plan.steps.iter().filter(|action| is_changing(action)).flat_map(|action| action.change.resources());
            let changed = changed.filter_map(|resource| operations.units.get(resource.name())).cloned().collect::<BTreeSet<_>>();
            let progress = docker.advance_plan(project, core::mem::take(&mut operations.plan), bound).await;
            let pending = operations.instances.values().filter_map(|instance| held.instances.get(&instance.name)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
            let occupied = progress.failed.iter().map(|(_, error)| match error {
                DockerError::PortAllocated { port, .. } if pending.contains(port) && !taken.contains(port) => Some(*port),
                _ => None,
            });
            let Some(occupied) = occupied.collect::<Option<BTreeSet<_>>>().filter(|occupied| !occupied.is_empty()) else { break (changed, progress) };
            taken.extend(occupied);
            let (next, again) = prepare(&taken, Some(&owners)).await?;
            held = next;
            operations = again.separated().1.into_iter().find(|(others, _)| !others.is_disjoint(&owners)).map_or_else(Operations::default, |(_, group)| group);
        };
        let Progress { failed, withheld, .. } = progress;
        let is_complete = failed.is_empty();
        let owned_by = |resource: &Resource| operations.units.get(resource.name()).cloned();
        let left = withheld.iter().map(|resource| (owned_by(resource), DockerError::Withheld { resource: resource.clone() }.into()));
        let unstarted = failed.into_iter().map(|(resource, error)| (owned_by(&resource), error.into())).chain(left);
        let unstarted = unstarted.chain(operations.unread.into_iter().map(|(address, error)| (Some(address), error))).collect::<Vec<_>>();
        let recording = stream::iter(operations.instances).map(async |(address, instance)| {
            let is_started = unstarted.iter().all(|(owner, _)| owner.as_ref() != Some(&address));
            let known = held.instances.get(&instance.name).cloned();
            let is_changed = changed.contains(&address);
            let failures = OptionFuture::from(known.map(async |stored| {
                let reloaded = async {
                    let Some(server) = instance.server.as_ref().filter(|_| is_started) else { return Ok(()) };
                    Ok(ServiceTarget { docker, project, stored: held.stored(&instance.name)?, bound }.postgres()?.reload(&server.configuration()).await?)
                };
                let reloaded: Result<(), DeploymentError> = reloaded.await;
                let (kept, unread) = stored.observing(docker, instance.volume, is_changed, is_complete).await;
                let inserting = claim.update(|state| {
                    state.contents.record.instances.insert(instance.name, kept);
                    Ok::<_, DeploymentError>(())
                });
                inserting.await.map(|()| reloaded.err().into_iter().chain(unread.err()).collect::<Vec<_>>())
            }));
            failures.await.transpose().map(|failures| failures.unwrap_or_default().into_iter().map(|error| (Some(address.clone()), error)).collect::<Vec<_>>())
        });
        let recorded = recording.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
        let (settling, foreign): (Vec<_>, Vec<_>) = unstarted.into_iter().chain(recorded.into_iter().flatten()).partition(|(owner, _)| owner.as_ref().is_some_and(|owner| owners.contains(owner)));
        let mut outcomes = zirbana::errors::grouped::<_, _, Vec<_>>(settling.into_iter().filter_map(|(owner, error)| Some((owner?, [error]))));
        owners.iter().for_each(|address| settle(step, address, DeploymentError::all(outcomes.remove(address).unwrap_or_default())));
        DeploymentError::all(foreign.into_iter().map(|(_, error)| error))
    }));
    DeploymentError::all(started.await.into_iter().filter_map(Result::err))
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &provisioning::Step<'_, Address, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) {
    step.settle_part(&part(owner), result.map(|()| Outputs::default()));
}

// --- [VOLUMES]

impl Instance {
    async fn observing(self, docker: &Docker, volume: Option<(String, Option<Installation>)>, is_changed: bool, is_complete: bool) -> (Self, Result<(), DeploymentError>) {
        let Some((unit, postgres)) = volume else { return (self, Ok(())) };
        let is_recorded = !is_changed && self.volume_created_at.is_some() && self.postgres.as_deref() == postgres.as_ref() && (postgres.is_none() || self.system_identifier.is_some());
        if is_recorded {
            return (self, Ok(()));
        }
        let observed = async {
            let observed = match docker.api().inspect_volume(&unit).await {
                Err(Error::DockerResponseServerError { status_code: 404, .. }) if !is_complete && self.volume_conflict(&unit, None).is_none() => return Ok(None),
                Err(error @ Error::DockerResponseServerError { status_code: 404, .. }) =>
                    return Err(self.volume_conflict(&unit, None).map_or_else(|| error.into(), |reason| RecordError::Retained(NEVec::new(reason)).into())),
                observed => observed?,
            };
            RecordError::retained(self.volume_conflict(&unit, Some(&observed)))?;
            let cluster = OptionFuture::from(postgres.as_ref().map(async |_| {
                let found = docker::identity(docker, &unit, "postgres").await?.system;
                self.system_identifier.filter(|&expected| expected != found).map_or(Ok(found), |expected| Err(PostgresError::ClusterMismatch { expected, found }))
            }));
            Ok::<_, DeploymentError>(Some((created(&observed), cluster.await.transpose())))
        };
        match observed.await {
            Ok(None) => (self, Ok(())),
            Err(error) => (self, Err(error)),
            Ok(Some((created, Err(error)))) => (Self { volume_created_at: created, ..self }, Err(error.into())),
            Ok(Some((created, Ok(cluster)))) => (Self { postgres: postgres.map(Box::new), system_identifier: cluster.or(self.system_identifier), volume_created_at: created, ..self }, Ok(())),
        }
    }
}
