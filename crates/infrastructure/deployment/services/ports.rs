use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::errors::Error;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::projects::plan::{Change, Plan, Progress, Resource, Run};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_postgres::installation::Installation;
use zirbana_postgres::{PostgresError, docker};

use super::ServiceTarget;
use super::postgres::InstalledServer;
use crate::record::{Record, created};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Volume {
    pub(super) instance: Name,
    pub(super) unit: String,
    pub(super) postgres: Option<Installation>,
}

#[derive(Default)]
pub(crate) struct Operations {
    pub(crate) plan: Plan,
    pub(crate) servers: Vec<(Name, InstalledServer)>,
    pub(crate) volumes: Vec<Volume>,
    pub(crate) units: BTreeMap<String, Address>,
    pub(crate) unread: Vec<(Address, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn apply_with_ports(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    services: &[Name],
    bound: NonZero<usize>,
    mut refused: BTreeSet<NonZero<u16>>,
    mut record: Record,
    mut prepare: impl AsyncFnMut(&Docker, &Daemon, &BTreeSet<NonZero<u16>>, Record) -> Result<(Record, Operations), DeploymentError>,
) -> Result<(Record, Vec<(Option<Address>, DeploymentError)>), DeploymentError> {
    loop {
        let (mut next, Operations { plan, servers, volumes, units, unread }) = prepare(docker, daemon, &refused, record).await?;
        let changed = plan.steps.iter().filter(|step| !matches!(step.change, Change::Keep { update: None, run: None | Some(Run::Probe), .. })).flat_map(|step| step.change.resources());
        let changed = changed.filter_map(|resource| units.get(resource.name())).cloned().collect::<BTreeSet<_>>();
        let is_recorded = |volume: &Volume| {
            let held = next.instances.get(&volume.instance);
            held.is_some_and(|held| held.volume_created_at.is_some() && held.postgres.as_deref() == volume.postgres.as_ref() && (volume.postgres.is_none() || held.system_identifier.is_some()))
                && !changed.contains(&Segment::Instance(volume.instance.clone()).into())
        };
        let volumes = volumes.into_iter().filter(|volume| !is_recorded(volume)).collect::<Vec<_>>();
        let Progress { failed, withheld, .. } = docker.advance_plan(project, plan, bound).await;
        let pending = services.iter().filter_map(|instance| next.instances.get(instance)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
        let occupied = failed.iter().map(|(_, error)| match error {
            DockerError::PortAllocated { port, .. } if pending.contains(port) && !refused.contains(port) => Some(*port),
            _ => None,
        });
        if let Some(occupied) = occupied.collect::<Option<BTreeSet<_>>>().filter(|occupied| !occupied.is_empty()) {
            refused.extend(occupied);
            record = next;
            continue;
        }
        let owner = |resource: &Resource| units.get(resource.name()).cloned();
        let is_complete = failed.is_empty();
        let left_out = failed.iter().map(|(resource, _)| resource).chain(&withheld).filter_map(owner).chain(unread.iter().map(|(subject, _)| subject.clone())).collect::<BTreeSet<_>>();
        let configured = servers.iter().map(|(instance, installed)| (Address::from(Segment::Instance(instance.clone())), instance, installed)).filter(|(address, ..)| !left_out.contains(address));
        let reloading = stream::iter(configured).map(async |(address, instance, installed)| {
            let reloaded = async { Ok::<_, DeploymentError>(ServiceTarget { docker, project, stored: next.stored(instance)?, bound }.postgres()?.reload(&installed.configuration()).await?) };
            (address, reloaded.await)
        });
        let reloaded = reloading.buffered(bound.get()).filter_map(async |(address, result)| result.err().map(|error| (Some(address), error))).collect::<Vec<_>>().await;
        let left = withheld.iter().filter_map(|resource| Some((Some(owner(resource)?), DockerError::Withheld { resource: resource.clone() }.into())));
        let mut failures = failed.into_iter().map(|(resource, error)| (owner(&resource), error.into())).chain(left).chain(reloaded).collect::<Vec<_>>();
        failures.extend(unread.into_iter().map(|(subject, error)| (Some(subject), error)));
        failures.extend(record_volumes(docker, &mut next, volumes, bound, is_complete).await);
        return Ok((next, failures));
    }
}

async fn record_volumes(docker: &Docker, record: &mut Record, volumes: Vec<Volume>, bound: NonZero<usize>, complete: bool) -> Vec<(Option<Address>, DeploymentError)> {
    let held = &*record;
    let observing = stream::iter(volumes)
        .map(async |Volume { instance, unit, postgres }| {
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
        written.err().map(|error| (Some(Segment::Instance(instance).into()), error))
    });
    recorded.collect()
}
