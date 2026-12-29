use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_docker::projects::plan::{Plan, Progress};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::dependencies::Dependencies;
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::ServiceTarget;
use crate::DeploymentError;
use crate::state::record::{MountPoint, Replica, Retained};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Installing {
    pub(super) name: Name,
    pub(super) postgres: Option<(docker::Configuration, Installation)>,
    pub(super) volumes: BTreeMap<String, String>,
}

#[derive(Default)]
pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) prepared: BTreeMap<Address, Outputs>,
    pub(crate) instances: BTreeMap<Address, Installing>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) ports: BTreeMap<Address, NonZero<u16>>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operations {
    pub(crate) fn record(&self, claim: &Claim, machine: Option<&Name>, Snapshot { volumes, checkout, .. }: &mut Snapshot) {
        checkout.iter_mut().for_each(|checkout| checkout.ports.extend(self.ports.clone()));
        let mounted = self.instances.iter().filter(|(owner, _)| claim.writes(owner)).flat_map(|(owner, held)| held.volumes.iter().map(move |(path, volume)| (owner, path, volume)));
        mounted.for_each(|(owner, path, volume)| {
            let replica = Replica { owner: owner.clone(), machine: machine.cloned(), number: None };
            volumes.0.entry(MountPoint { replica, path: path.clone() }).or_insert_with(|| Retained { volume: volume.clone(), created: None, .. });
        });
    }

    pub(crate) fn of(self, is_included: impl Fn(&Address) -> bool) -> Result<Self, DockerError> {
        let Self { plan, prepared, instances, units, ports, unread } = self;
        Ok(Self {
            plan: plan.select(|resource| units.get(resource.name()).is_none_or(&is_included))?,
            prepared: prepared.into_iter().filter(|(address, _)| is_included(address)).collect(),
            instances: instances.into_iter().filter(|(address, _)| is_included(address)).collect(),
            units: units.into_iter().filter(|(_, owner)| is_included(owner)).collect(),
            ports: ports.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
            unread: unread.into_iter().filter(|(owner, _)| is_included(owner)).collect(),
        })
    }

    fn separated(self) -> Vec<(BTreeSet<Address>, Self)> {
        let Self { plan, mut prepared, mut instances, mut units, mut ports, mut unread } = self;
        let parts = plan.separate(|resource| units.get(resource.name()).cloned());
        let started = parts.iter().flat_map(|(owners, _)| owners).collect::<BTreeSet<_>>();
        let idle = units.values().chain(unread.iter().map(|(owner, _)| owner)).filter(|owner| !started.contains(owner)).cloned().collect::<BTreeSet<_>>();
        let parts = parts.into_iter().chain(idle.into_iter().map(|owner| (BTreeSet::from([owner]), Plan::default())));
        let groups = parts.map(|(owners, part)| {
            let operations = Self {
                plan: part,
                prepared: prepared.extract_if(.., |address, _| owners.contains(address)).collect(),
                instances: instances.extract_if(.., |address, _| owners.contains(address)).collect(),
                units: units.extract_if(.., |_, owner| owners.contains(owner)).collect(),
                ports: ports.extract_if(.., |owner, _| owners.contains(owner)).collect(),
                unread: unread.extract_if(.., |(owner, _)| owners.contains(owner)).collect(),
            };
            (owners, operations)
        });
        groups.collect()
    }
}

// --- [EXECUTION]

pub(crate) fn unmounted(step: &Step<'_, Address, DeploymentError>, dependencies: &Dependencies) -> BTreeSet<Address> {
    let unavailable = step.incomplete();
    dependencies.links().iter().filter(|link| link.to.kind() == Kind::Volume && unavailable.contains(&link.to)).map(|link| link.from.clone()).collect()
}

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
    let starting = stream::iter(prepared.separated()).map(async |(owners, mut operations)| {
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
            let containers = state.checkout.iter().flat_map(|checkout| &checkout.ports).filter(|(_, port)| occupied.contains(port)).map(|(container, _)| container.clone());
            let mut redrawn = holders.map(|(name, held)| held.address(name)).chain(containers).collect::<BTreeSet<_>>();
            if redrawn.is_empty() {
                break progress;
            }
            redrawn.extend(owners.iter().cloned());
            taken.extend(occupied);
            let retry = prepare(&taken, Some(&redrawn)).await?;
            operations = Operations { plan: retry.plan.without_removals(), ..retry }.of(|owner| owners.contains(owner))?;
        };
        let left = withheld.into_iter().map(|(resource, needs)| {
            let reason = format!("{resource} stays as it was, as it needs {}", needs.iter().format(", "));
            (resource, DeploymentError::Reported(reason))
        });
        let stopped = failed.into_iter().map(|(resource, error)| (resource, error.into())).chain(left);
        let unstarted = stopped.map(|(resource, error)| (operations.units.get(resource.name()).cloned(), [error]));
        let unread = operations.unread.into_iter().map(|(owner, error)| (Some(owner), [error]));
        let mut failures = grouped::<_, _, Vec<DeploymentError>>(unstarted.chain(unread));
        let installed = operations.instances.into_iter().map(|(address, instance)| (Some(address), instance)).filter(|(owner, _)| !failures.contains_key(owner));
        let recording = stream::iter(installed).map(async |(owner, instance)| {
            let recorded = instance.record(docker, project, bound, claim).await;
            Ok::<_, DeploymentError>((owner, DeploymentError::contained(recorded)?.err()))
        });
        let recorded = recording.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
        recorded.into_iter().for_each(|(owner, error)| failures.entry(owner).or_default().extend(error));
        owners.iter().for_each(|address| {
            let result = DeploymentError::all(failures.remove(&Some(address.clone())).unwrap_or_default());
            step.settle_part(&part(address), result.map(|()| operations.prepared.remove(address).unwrap_or_default()));
        });
        DeploymentError::all(failures.into_values().flatten())
    });
    let started = starting.buffered(bound.get()).collect::<Vec<_>>().await;
    DeploymentError::all(started.into_iter().filter_map(Result::err))
}

pub(crate) fn part(owner: &Address) -> Address { if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() } }

pub(crate) fn settle(step: &Step<'_, Address, DeploymentError>, owner: &Address, result: Result<(), DeploymentError>) { step.settle_part(&part(owner), result.map(|()| Outputs::default())); }

// --- [RECORDS]

impl Installing {
    async fn record(self, docker: &Docker, project: &Project, bound: NonZero<usize>, claim: &Claim) -> Result<(), DeploymentError> {
        let Self { name, postgres, volumes } = self;
        let (state, unit) = (claim.state(), project.container_name(&name));
        let stored = state.services.stored(&name)?;
        let postgres = postgres.map(async |(server, installation)| {
            ServiceTarget { docker, project, stored, bound }.postgres()?.reload(&server).await?;
            match stored.instance.system_identifier {
                Some(_) if stored.instance.postgres.as_deref() == Some(&installation) => Ok(()),
                prior => {
                    let system = match prior {
                        Some(system) => system,
                        None => docker::identity(docker, &unit, "postgres").await?.system,
                    };
                    claim
                        .update(|next| {
                            next.services.instances.entry(name.clone()).and_modify(|held| (held.postgres, held.system_identifier) = (Some(Box::new(installation)), Some(system)));
                            Ok::<_, DeploymentError>(())
                        })
                        .await
                }
            }
        });
        OptionFuture::from(postgres).await.transpose()?;
        let updated = claim.state();
        let current = updated.services.stored(&name)?;
        let preserve = current.instance.volume.as_ref().or_else(|| volumes.values().next()).filter(|_| current.instance.keeps_data());
        let saving = preserve.map(async |volume| super::access::keep(docker, project, &updated, &name, volume).await);
        OptionFuture::from(saving).await.transpose().map(drop)
    }
}
