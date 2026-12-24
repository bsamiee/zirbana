use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::errors::Error;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use zirbana::names::Name;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;

use super::ServiceTarget;
use super::postgres::InstalledServer;
use crate::record::{Record, created};
use crate::{DeploymentError, DriverError, RecordError};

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn apply_with_ports(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    services: &[Name],
    bound: NonZero<usize>,
    mut refused: BTreeSet<NonZero<u16>>,
    mut record: Record,
    mut prepare: impl AsyncFnMut(&Docker, &Daemon, &BTreeSet<NonZero<u16>>, Record) -> Result<(Record, Operations), DeploymentError>,
) -> Result<(Record, Vec<DriverError>), DeploymentError> {
    loop {
        let (mut next, Operations { plan, servers, volumes }) = prepare(docker, daemon, &refused, record).await?;
        let mut failed = match docker.apply_plan(project, plan, bound).await {
            Ok(_) => {
                let reloading = stream::iter(&servers).map(async |(instance, installed)| {
                    let server = ServiceTarget { docker, project, stored: next.stored(instance)?, bound }.postgres()?;
                    Ok::<_, DriverError>(server.reload(&installed.configuration()).await?)
                });
                reloading.buffered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await
            }
            Err(errors) => {
                let pending = services.iter().filter_map(|instance| next.instances.get(instance)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
                let occupied = errors
                    .iter()
                    .map(|error| match error {
                        DockerError::PortAllocated { port, .. } if pending.contains(port) && !refused.contains(port) => Some(*port),
                        _ => None,
                    })
                    .collect::<Option<BTreeSet<_>>>();
                if let Some(occupied) = occupied {
                    refused.extend(occupied);
                    record = next;
                    continue;
                }
                errors.into_iter().map(DriverError::from).collect()
            }
        };
        let complete = failed.is_empty();
        failed.extend(record_volumes(docker, &mut next, volumes, bound, complete).await);
        return Ok((next, failed));
    }
}

async fn record_volumes(docker: &Docker, record: &mut Record, volumes: Vec<Volume>, bound: NonZero<usize>, complete: bool) -> Vec<DriverError> {
    let held = &*record;
    let observing = stream::iter(volumes)
        .map(async |Volume { instance, unit, postgres }| {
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
            }))
            .await
            .transpose();
            Ok::<_, DriverError>(Some((instance, created(&observed), postgres, cluster)))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let recorded = observing.into_iter().filter_map(Result::transpose).map(|observed| {
        let (instance, created, postgres, cluster) = observed?;
        let row = record.instances.get_mut(&instance).ok_or_else(|| PlanError::unrecorded(&instance))?;
        row.volume_created_at = created;
        row.system_identifier = cluster?.or(row.system_identifier);
        row.postgres = postgres.map(Box::new);
        Ok(())
    });
    recorded.filter_map(Result::err).collect()
}
