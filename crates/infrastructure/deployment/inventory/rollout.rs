use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use zirbana::names::Name;
use zirbana::resource::postgres::Setting;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Host, Project};
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{InstallationError, POOLER, POOLER_PORT, PORT};
use zirbana_placement::catalog::{Member, requirements};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, Placed, ShareKind};
use zirbana_postgres::configuration::SettingChanges;
use zirbana_postgres::extensions::{ExtensionChange, ExtensionRequest};
use zirbana_postgres::{Endpoints, pgbouncer};
use zirbana_state::environment::Snapshot;
use zirbana_state::errors::StateFailure;

use super::{Inventory, ssh};
use crate::DeploymentError;
use crate::containers::{pinned, read_file};
use crate::services::definitions::postgres::LIMITS;
use crate::services::postgres::{argument, changes};
use crate::shares::{container, postgres_admin, postgres_port, postgres_server};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parameters: Option<SettingChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<BTreeMap<String, Vec<ExtensionChange>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pooler_loaded: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unavailable: Vec<String>,
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let image = match self.pull {
            Some(true) => "pull",
            Some(false) => "cached",
            None => "unknown cache identity for",
        };
        write!(f, "{image} {}", self.image)?;
        if let Some(volume) = &self.volume {
            write!(f, ", reuse volume {volume}")?;
        }
        if let Some(parameters) = &self.parameters {
            if !parameters.restart.is_empty() {
                write!(f, ", restart for {}", parameters.restart.iter().format(", "))?;
            } else if !parameters.reload.is_empty() {
                write!(f, ", reload {}", parameters.reload.iter().format(", "))?;
            } else if !parameters.loaded {
                f.write_str(", reload pending configuration")?;
            }
        }
        if self.pooler_loaded == Some(false) {
            f.write_str(", reload pending PgBouncer limits")?;
        }
        self.extensions.iter().flatten().try_for_each(|(database, changes)| {
            changes.iter().try_for_each(|change| {
                let previous = change.installed.as_deref().unwrap_or("absent");
                let dependency = if change.dependency { " (dependency)" } else { "" };
                write!(f, "\n    {database} {} {previous} → {}{dependency}", change.name, change.version)
            })
        })?;
        self.unavailable.iter().try_for_each(|failed| write!(f, "\n    unknown: {failed}"))
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Machine<'host> {
    project: &'host Project,
    connection: &'host zirbana_ssh::Client,
    state: &'host Snapshot,
    settings: &'host BTreeMap<String, Setting>,
    docker: Docker,
    observed: Observation,
    bound: NonZero<usize>,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&bollard::models::ContainerInspectResponse> {
        self.observed.containers.iter().find(|held| {
            held.name.as_ref().is_some_and(|name| name.trim_start_matches('/') == unit)
                && held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true))
        })
    }

    async fn service(&self, instance: &Instance<Placed>, member: Member) -> Result<Service, DeploymentError> {
        let target = instance.name();
        let unit = self.project.container_name(target);
        let stored = self.state.record.instances.get(target);
        let volume = self.observed.volumes.iter().find(|volume| volume.name == unit);
        if let Some(record) = stored
            && let Some(reason) = crate::services::lost_volume(record, &unit, volume)
        {
            return Err(StateFailure::Ownership(NEVec::new(reason)).into());
        }
        let volume = volume.map(|held| held.name.clone());
        let running = self.running(&unit);
        let config = running.and_then(|container| container.config.as_ref());
        let running_image = running.and_then(|held| held.image.clone());
        let databases = instance
            .shares
            .iter()
            .filter_map(|share| match &share.kind {
                ShareKind::Database { extensions, settings, .. } =>
                    Some((share.spelling.as_str(), extensions, (crate::services::postgres::extensions(extensions), crate::services::postgres::settings(settings)))),
                _ => None,
            })
            .collect::<Vec<_>>();
        let unsupported = |source: InstallationError| DeploymentError::Unsupported { target: target.clone(), reason: source.to_string() };
        let (image, desired) = match member {
            Member::Postgres => {
                let requested = Installation::requested(databases.iter().map(|&(database, extensions, _)| (database, extensions))).map_err(unsupported)?;
                let installation = match &volume {
                    Some(_) => requested.preserving(stored.and_then(|record| record.postgres.as_deref()).into()).map_err(unsupported)?,
                    None => requested,
                };
                (pinned(&installation.image()), Some(installation.parameters(self.settings).map_err(unsupported)?))
            }
            _ => (pinned(member.image()), None),
        };
        let identity = running.and_then(|held| held.id.as_deref()).filter(|_| config.and_then(|body| body.cmd.as_ref()).is_some_and(|args| args.contains(&argument())));
        let digest = image.digest.to_string();
        let running_manifest = running.and_then(|held| held.image_manifest_descriptor.as_ref()?.digest.as_deref());
        let native = async {
            match (member, running_manifest, running_image.as_deref()) {
                (Member::Postgres, Some(manifest), _) if manifest == digest => Ok(true),
                (Member::Postgres, _, Some(image_id)) => self.docker.image(image_id, None).await.map(|held| held.is_some_and(|held| held.has_digest(&image.digest))),
                _ => Ok(false),
            }
        };
        let (cached, compatible) = tokio::join!(self.docker.has_image(&image), native);
        let mut unavailable = Vec::new();
        let known = stored.filter(|_| answer(compatible.map(Some), &mut unavailable) == Some(true));
        let requests = databases.iter().map(|(database, _, (extensions, settings))| (*database, ExtensionRequest { extensions, settings })).collect();
        let (parameters, proposed, pool) = tokio::join!(
            OptionFuture::from(
                identity
                    .zip(desired.as_ref())
                    .zip(stored)
                    .map(async |((id, settings), record)| { Ok::<_, DeploymentError>(changes(&self.docker, id, postgres_admin(record, target)?, settings, record.system_identifier).await?) })
            ),
            OptionFuture::from(known.map(|record| self.extensions(target, record, &requests))),
            OptionFuture::from(known.map(|record| self.pooler(target, record))),
        );
        let pull = answer(cached.map(|cached| Some(!cached)), &mut unavailable);
        let parameters = answer(parameters.transpose(), &mut unavailable);
        let extensions = answer(proposed.transpose(), &mut unavailable);
        let pooler_loaded = answer(pool.transpose().map(Option::flatten), &mut unavailable);
        Ok(Service { image: image.reference, pull, running_image, volume, parameters, extensions, pooler_loaded, unavailable })
    }

    async fn pooler(&self, instance: &Name, stored: &zirbana_state::record::Instance) -> Result<Option<bool>, DeploymentError> {
        let name = container(self.project, instance, Some(POOLER))?;
        let Some(id) = self.running(&name).and_then(|held| held.id.as_deref()) else { return Ok(None) };
        let file = read_file(&self.docker, id, LIMITS).await?;
        let remote = postgres_port(stored, instance, POOLER_PORT)?;
        let admin = postgres_admin(stored, instance)?;
        let Some(file) = file.filter(|bytes| !bytes.is_empty()) else { return Ok(Some(false)) };
        let loaded = self.forwarded(remote, async |port| pgbouncer::active_limits(port, admin, Some(file.as_slice())).await).await?;
        Ok(Some(loaded.is_some()))
    }

    async fn extensions(
        &self,
        instance: &Name,
        stored: &zirbana_state::record::Instance,
        databases: &BTreeMap<&str, ExtensionRequest<'_>>,
    ) -> Result<BTreeMap<String, Vec<ExtensionChange>>, DeploymentError> {
        if databases.values().all(|requested| requested.extensions.is_empty()) {
            return Ok(BTreeMap::new());
        }
        let admin = postgres_admin(stored, instance)?;
        let remote = postgres_port(stored, instance, PORT)?;
        let changes = async |server| postgres_server(Endpoints { server, pooler: server, password: admin }, self.bound).extension_changes(databases).await;
        self.forwarded(remote, changes).await
    }

    async fn forwarded<T, E>(&self, remote: NonZero<u16>, query: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, DeploymentError>
    where DeploymentError: From<E> {
        let tunnel = self.connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, remote.get())).into()).await?;
        let changes = query(tunnel.port()).await;
        DeploymentError::cleaned(changes.map_err(DeploymentError::from), tunnel.close().await.map_err(DeploymentError::Ssh))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn rollout(
        &mut self,
        project: &Project,
        placement: &Placement,
        settings: &BTreeMap<String, Setting>,
        machines: &BTreeMap<Name, zirbana_ssh::Client>,
        state: &Snapshot,
        bound: NonZero<usize>,
    ) {
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { member, on } = &instance.placed.form else { return None };
            requirements(instance.category, *member)?;
            let host = self.machines.get(on.name())?.host.as_ref()?;
            matches!(host.docker, ssh::Docker::Available { .. }).then_some((on.name(), [(instance, *member)]))
        });
        let grouped = zirbana::errors::grouped::<_, _, Vec<_>>(managed);
        let results = stream::iter(grouped)
            .map(async |(machine, instances)| {
                let available = async {
                    let connection = machines.get(machine).ok_or_else(|| DeploymentError::Unplaced { environment: machine.clone() })?;
                    let docker = Docker::connect(Host::from(connection))?;
                    let observed = docker.observe_project(project, bound).await?;
                    let host = Machine { project, connection, state, settings, docker, observed, bound };
                    let results =
                        stream::iter(instances).map(async |(instance, member)| (instance.name().clone(), host.service(instance, member).await)).buffered(bound.get()).collect::<Vec<_>>().await;
                    Ok::<_, DeploymentError>(results)
                }
                .await;
                (machine, available)
            })
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await;
        for (machine, services) in results {
            match services {
                Err(error) => self.failures.push(format!("{machine}: {}", Report::new(error))),
                Ok(services) => {
                    let (plans, errors): (BTreeMap<_, _>, Vec<_>) = services
                        .into_iter()
                        .map(|(id, service)| match service {
                            Ok(observation) => Ok((id, observation)),
                            Err(error) => Err(format!("{machine}/{id}: {}", Report::new(error))),
                        })
                        .partition_result();
                    self.failures.extend(errors);
                    self.failures.extend(plans.iter().flat_map(|(id, observation)| observation.unavailable.iter().map(move |error| format!("{machine}/{id}: {error}"))));
                    if let Some(target) = self.machines.get_mut(machine) {
                        target.services = plans;
                    }
                }
            }
        }
    }
}

fn answer<T>(observation: Result<Option<T>, impl core::error::Error>, unavailable: &mut Vec<String>) -> Option<T> {
    observation.inspect_err(|error| unavailable.push(Report::new(error).to_string())).ok().flatten()
}
