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
use zirbana_placement::PlanError;
use zirbana_postgres::installation::Installation;
use zirbana_postgres::{PostgresError, docker};
use zirbana_provisioning::execution::{self as provisioning, Outputs};

use super::postgres::InstalledServer;
use super::{ServiceTarget, record_instance};
use crate::record::{Record, created};
use crate::state::Claim;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ServiceVolume {
    pub(super) instance: Name,
    pub(super) unit: String,
    pub(super) postgres: Option<Installation>,
}

#[derive(Default)]
pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) servers: Vec<(Name, InstalledServer)>,
    pub(crate) volumes: Vec<ServiceVolume>,
    pub(crate) instances: BTreeMap<Name, Address>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

struct Group {
    owners: BTreeSet<Address>,
    operations: Operations,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operations {
    pub(crate) fn removals(self) -> Plan {
        let steps = self.plan.steps.into_iter().filter(|step| matches!(step.change, Change::Remove { .. })).collect::<Vec<_>>();
        let leaving = steps.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        Plan { steps: steps.into_iter().map(|step| Step { needs: &step.needs & &leaving, ..step }).collect() }
    }

    pub(crate) fn without_removals(self) -> Self {
        let needed = self.plan.steps.iter().filter(|step| !matches!(step.change, Change::Remove { .. })).flat_map(|step| step.needs.clone()).collect::<BTreeSet<_>>();
        let is_due = |step: &Step| !matches!(&step.change, Change::Remove { resource, .. } if !needed.contains(resource));
        Self { plan: Plan { steps: self.plan.steps.into_iter().filter(is_due).collect() }, ..self }
    }

    pub(crate) fn of(mut self, is_included: impl Fn(&Address) -> bool) -> Self {
        let is_kept = |change: &Change| change.resources().iter().filter_map(|resource| self.units.get(resource.name())).all(&is_included);
        self.plan.steps.retain(|step| is_kept(&step.change));
        self.instances.retain(|_, address| is_included(address));
        self.servers.retain(|(instance, _)| self.instances.contains_key(instance));
        self.volumes.retain(|volume| self.instances.contains_key(&volume.instance));
        self.unread.retain(|(owner, _)| is_included(owner));
        self.units.retain(|_, owner| is_included(owner));
        self
    }

    fn separated(self) -> (Plan, Vec<Group>) {
        let Self { plan, mut servers, mut volumes, instances, units, mut unread } = self;
        let (images, changing): (BTreeMap<_, _>, Vec<_>) = plan.steps.into_iter().partition_map(|step| match step.change {
            Change::Pull(image) => Either::Left((image.reference.clone(), image)),
            change => Either::Right(Step { change, needs: step.needs }),
        });
        let (networks, containers): (Vec<_>, Vec<_>) = changing.into_iter().partition(|step| matches!(step.change, Change::CreateNetwork(_)));
        let created = networks.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        let joined = containers.into_iter().fold(Vec::<(BTreeSet<String>, BTreeSet<Address>, Vec<Step>)>::new(), |groups, mut step| {
            step.needs.retain(|need| !created.contains(need));
            let resources = step.change.resources();
            let owners = resources.iter().filter_map(|resource| units.get(resource.name())).cloned().collect::<BTreeSet<_>>();
            let needed = step.needs.iter().filter(|need| !matches!(need, Resource::Image(_)));
            let names = resources.iter().chain(needed).map(ToString::to_string).chain(owners.iter().map(ToString::to_string)).collect::<BTreeSet<_>>();
            let (joining, mut apart): (Vec<_>, Vec<_>) = groups.into_iter().partition(|(held, ..)| !held.is_disjoint(&names));
            apart.push(
                joining.into_iter().fold((names, owners, vec![step]), |(known, ours, later), (held, theirs, earlier)| (&known | &held, &ours | &theirs, earlier.into_iter().chain(later).collect())),
            );
            apart
        });
        let started = joined.iter().flat_map(|(_, owners, _)| owners.clone()).collect::<BTreeSet<_>>();
        let idle = units.values().chain(unread.iter().map(|(owner, _)| owner)).filter(|owner| !started.contains(owner)).cloned().collect::<BTreeSet<_>>();
        let separate = joined.into_iter().map(|(_, owners, steps)| (owners, steps)).chain(idle.into_iter().map(|owner| (BTreeSet::from([owner]), Vec::new())));
        let groups = separate.map(|(owners, steps)| {
            let instances = instances.iter().filter(|(_, address)| owners.contains(address)).map(|(name, address)| (name.clone(), address.clone())).collect::<BTreeMap<_, _>>();
            let is_owned = |instance: &Name| instances.contains_key(instance);
            let needed = steps.iter().flat_map(|step| step.needs.iter().map(Resource::name)).collect::<BTreeSet<_>>();
            let pulled = images.iter().filter(|(reference, _)| needed.contains(reference.as_str())).map(|(_, image)| Step { change: Change::Pull(image.clone()), .. });
            let pulled = Plan { steps: pulled.collect() };
            let operations = Self {
                plan: Plan { steps: pulled.steps.into_iter().chain(steps).collect() },
                servers: servers.extract_if(.., |(instance, _)| is_owned(instance)).collect(),
                volumes: volumes.extract_if(.., |volume| is_owned(&volume.instance)).collect(),
                instances: instances.clone(),
                units: units.iter().filter(|(_, owner)| owners.contains(owner)).map(|(unit, owner)| (unit.clone(), owner.clone())).collect(),
                unread: unread.extract_if(.., |(owner, _)| owners.contains(owner)).collect(),
            };
            Group { owners, operations }
        });
        (Plan { steps: networks }, groups.collect())
    }
}

const fn is_changing(step: &Step) -> bool { !matches!(step.change, Change::Keep { update: None, run: None | Some(Run::Probe), .. }) }

pub(crate) async fn start(
    (docker, project): (&Docker, &Project),
    bound: NonZero<usize>,
    refused: BTreeSet<NonZero<u16>>,
    prepare: impl AsyncFn(&BTreeSet<NonZero<u16>>, Option<&BTreeSet<Address>>) -> Result<(Record, Operations), DeploymentError>,
    claim: &Claim,
    step: &provisioning::Step<'_, Address, DeploymentError>,
) -> Result<(), DeploymentError> {
    let (drawn, planned) = prepare(&refused, None).await?;
    let (networks, groups) = planned.separated();
    docker.apply_plan(project, networks, bound).await?;
    let (drawn, refused, prepare) = (&drawn, &refused, &prepare);
    let started = join_all(groups.into_iter().map(async |Group { owners, mut operations }| {
        let (mut held, mut taken) = (drawn.clone(), refused.clone());
        let instances = operations.instances.clone();
        let (changed, failures, withheld) = loop {
            let changed = operations.plan.steps.iter().filter(|action| is_changing(action)).flat_map(|action| action.change.resources());
            let changed = changed.filter_map(|resource| operations.units.get(resource.name())).cloned().collect::<BTreeSet<_>>();
            let Progress { failed, withheld, .. } = docker.advance_plan(project, core::mem::take(&mut operations.plan), bound).await;
            let pending = instances.keys().filter_map(|name| held.instances.get(name)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
            let occupied = failed.iter().map(|(_, error)| match error {
                DockerError::PortAllocated { port, .. } if pending.contains(port) && !taken.contains(port) => Some(*port),
                _ => None,
            });
            match occupied.collect::<Option<BTreeSet<_>>>().filter(|occupied| !occupied.is_empty()) {
                None => break (changed, failed, withheld),
                Some(occupied) => {
                    taken.extend(occupied);
                    let (next, again) = prepare(&taken, Some(&owners)).await?;
                    held = next;
                    operations = again.separated().1.into_iter().find(|group| !group.owners.is_disjoint(&owners)).map_or_else(Operations::default, |group| group.operations);
                }
            }
        };
        let Operations { servers, volumes, units, unread, .. } = operations;
        let is_recorded = |volume: &ServiceVolume| {
            let stored = held.instances.get(&volume.instance);
            stored
                .is_some_and(|stored| stored.volume_created_at.is_some() && stored.postgres.as_deref() == volume.postgres.as_ref() && (volume.postgres.is_none() || stored.system_identifier.is_some()))
                && !instances.get(&volume.instance).is_some_and(|address| changed.contains(address))
        };
        let volumes = volumes.into_iter().filter(|volume| !is_recorded(volume)).collect::<Vec<_>>();
        let is_complete = failures.is_empty();
        let owner = |resource: &Resource| units.get(resource.name()).cloned();
        let left = withheld.iter().map(|resource| (owner(resource), DockerError::Withheld { resource: resource.clone() }.into()));
        let mut failures = failures.into_iter().map(|(resource, error)| (owner(&resource), error.into())).chain(left).collect::<Vec<_>>();
        failures.extend(unread.into_iter().map(|(address, error)| (Some(address), error)));
        for (instance, installed) in &servers {
            let Some(address) = instances.get(instance) else { continue };
            if failures.iter().all(|(failed, _)| failed.as_ref() != Some(address)) {
                let reloaded = async { Ok::<_, DeploymentError>(ServiceTarget { docker, project, stored: held.stored(instance)?, bound }.postgres()?.reload(&installed.configuration()).await?) };
                failures.extend(reloaded.await.err().map(|error| (Some(address.clone()), error)));
            }
        }
        failures.extend(record_volumes(docker, (&mut held, &instances), volumes, bound, is_complete).await);
        for name in instances.keys() {
            if let Some(instance) = held.instances.get(name) {
                record_instance(claim, name, instance).await?;
            }
        }
        for address in &owners {
            settle(step, address, DeploymentError::all(failures.extract_if(.., |(failed, _)| failed.as_ref() == Some(address)).map(|(_, error)| error)));
        }
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))
    }));
    DeploymentError::all(started.await.into_iter().filter_map(Result::err))
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &provisioning::Step<'_, Address, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) {
    step.settle_part(&part(owner), result.map(|()| Outputs::default()));
}

async fn record_volumes(
    docker: &Docker,
    (record, instances): (&mut Record, &BTreeMap<Name, Address>),
    volumes: Vec<ServiceVolume>,
    bound: NonZero<usize>,
    complete: bool,
) -> Vec<(Option<Address>, DeploymentError)> {
    let held = &*record;
    let observing = stream::iter(volumes)
        .map(async |ServiceVolume { instance, unit, postgres }| {
            let read = async {
                let stored = held.stored(&instance)?.instance;
                let observed = match docker.api().inspect_volume(&unit).await {
                    Err(Error::DockerResponseServerError { status_code: 404, .. }) if !complete && stored.volume_conflict(&unit, None).is_none() => return Ok(None),
                    Err(error @ Error::DockerResponseServerError { status_code: 404, .. }) =>
                        return Err(stored.volume_conflict(&unit, None).map_or_else(|| error.into(), |reason| RecordError::Retained(NEVec::new(reason)).into())),
                    observed => observed?,
                };
                stored.volume_conflict(&unit, Some(&observed)).map_or(Ok(()), |reason| Err(RecordError::Retained(NEVec::new(reason))))?;
                let cluster = OptionFuture::from(postgres.as_ref().map(async |_| {
                    let found = docker::identity(docker, &unit, "postgres").await?.system;
                    stored.system_identifier.filter(|&expected| expected != found).map_or(Ok(found), |expected| Err(PostgresError::ClusterMismatch { expected, found }))
                }));
                let cluster = cluster.await.transpose();
                Ok::<_, DeploymentError>(Some((created(&observed), postgres, cluster)))
            };
            (instance.clone(), read.await)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let recorded = observing.into_iter().filter_map(|(instance, observed)| {
        let observed = observed.transpose()?;
        let written = observed.and_then(|(created, postgres, cluster)| {
            let row = record.instances.get_mut(&instance).ok_or_else(|| PlanError::unrecorded(&instance))?;
            row.volume_created_at = created;
            row.system_identifier = cluster?.or(row.system_identifier);
            row.postgres = postgres.map(Box::new);
            Ok(())
        });
        written.err().map(|error| (instances.get(&instance).cloned(), error))
    });
    recorded.collect()
}
