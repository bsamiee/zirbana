use core::fmt;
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
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::Installation;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::configuration::SettingChanges;
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::{Endpoints, PostgresError, Server, ServerSpec};
use zirbana_state::environment::Snapshot;

use super::{Inventory, ssh};
use crate::containers::pinned;
use crate::record::Deployed;
use crate::services::ServiceTarget;
use crate::services::postgres::{DatabaseRequest, InstalledServer, invalid, passwords, recorded_roles};
use crate::{DeploymentError, RecordError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub(crate) image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) volume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) created: Option<jiff::Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parameters: Option<SettingChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<BTreeMap<String, Vec<ExtensionChange>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outdated_collations: BTreeMap<String, String>,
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
        self.extensions.iter().flatten().try_for_each(|(database, changes)| {
            changes.iter().try_for_each(|change| {
                let previous = change.installed.as_deref().unwrap_or("absent");
                let dependency = if change.dependency { " (dependency)" } else { "" };
                write!(f, "\n    {database} {} {previous} → {}{dependency}", change.name, change.version)
            })
        })?;
        self.outdated_collations.iter().try_for_each(|(database, version)| write!(f, "\n    {database} rebuild text indexes sorted by collation version {version}"))?;
        self.unavailable.iter().try_for_each(|failed| write!(f, "\n    unknown: {failed}"))
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Machine<'host> {
    project: &'host Project,
    state: &'host Snapshot<Deployed>,
    settings: &'host BTreeMap<String, Setting>,
    docker: Docker,
    observed: Observation,
    memory: (Option<u64>, usize),
    bound: NonZero<usize>,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&bollard::models::ContainerInspectResponse> {
        self.observed.containers.iter().find(|held| {
            held.name.as_ref().is_some_and(|name| name.trim_start_matches('/') == unit)
                && held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true))
        })
    }

    async fn service(&self, instance: &Instance<InstancePlacement>, engine: ServiceEngine) -> Result<Service, DeploymentError> {
        let target = instance.name();
        let unit = self.project.container_name(target);
        let stored = self.state.contents.record.stored(target).ok();
        let volume = self.observed.volumes.iter().find(|volume| volume.name == unit);
        if let Some(record) = stored
            && let Some(reason) = record.instance.volume_conflict(&unit, volume)
        {
            return Err(RecordError::Retained(NEVec::new(reason)).into());
        }
        let created = volume.and_then(crate::record::created);
        let volume = volume.map(|held| held.name.clone());
        let running = self.running(&unit);
        let running_image = running.and_then(|held| held.image.clone());
        let databases = instance.shares.iter().filter_map(|share| match &share.kind {
            ShareKind::Database { extensions, settings, limits, .. } => Some((extensions, DatabaseRequest::new((&share.owner, &share.native_name), (extensions, settings), *limits, share.replicas))),
            _ => None,
        });
        let (requested, databases): (Vec<_>, Vec<_>) = databases.unzip();
        let unsupported = invalid(target);
        let (image, desired) = match engine {
            ServiceEngine::Postgres => {
                let installation = Installation::requested(databases.iter().map(|database| database.native_name).zip(requested)).map_err(&unsupported)?;
                let installation = match &volume {
                    Some(_) => installation.preserving(stored.and_then(|record| record.instance.postgres.as_deref())).map_err(&unsupported)?,
                    None => installation,
                };
                let installed = InstalledServer::new(&installation, self.settings, self.memory).map_err(&unsupported)?;
                (installed.image.clone(), Some(installed))
            }
            _ => (pinned(engine.image()), None),
        };
        let digest = image.digest.to_string();
        let running_manifest = running.and_then(|held| held.image_manifest_descriptor.as_ref()?.digest.as_deref());
        let holds = async |name: &str| self.docker.image(name, None).await.map(|held| held.is_some_and(|held| held.has_digest(&image.digest)));
        let native = async {
            match (engine, running_manifest, running_image.as_deref()) {
                (ServiceEngine::Postgres, Some(manifest), _) if manifest == digest => Ok(true),
                (ServiceEngine::Postgres, _, Some(image_id)) => holds(image_id).await,
                _ => Ok(false),
            }
        };
        let (cached, compatible) = tokio::join!(holds(&image.reference), native);
        let mut unavailable = Vec::new();
        let known = stored.filter(|_| answer(compatible.map(Some), &mut unavailable) == Some(true));
        let server =
            stored.filter(|_| running.is_some() && desired.is_some()).map(|stored| ServiceTarget { docker: &self.docker, project: self.project, stored, bound: self.bound }.postgres()).transpose()?;
        let (parameters, proposed) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(&installed.configuration()).await)),
            OptionFuture::from(known.zip(server).map(async |(record, live)| {
                let specs = databases.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
                let recorded = recorded_roles(&databases, record.instance);
                let spec = ServerSpec { databases: &specs, logins: &[], recorded: &recorded };
                let observing = async |administered: Server<'_>| {
                    let direct = Server { endpoints: Endpoints { pooler: None, ..administered.endpoints }, ..administered };
                    Ok::<_, PostgresError>(direct.observe(&spec, &passwords(record.instance)).await)
                };
                live.administer(observing).await?.map_err(DeploymentError::from)
            })),
        );
        let pull = answer(cached.map(|cached| Some(!cached)), &mut unavailable);
        let parameters = answer(parameters.transpose(), &mut unavailable);
        let (extensions, outdated_collations) = answer(proposed.transpose(), &mut unavailable)
            .map(|live| (live.extension_changes, live.databases.into_iter().filter_map(|(name, held)| Some((name, held.outdated_collation?))).collect()))
            .unzip();
        Ok(Service { image: image.reference, pull, running_image, volume, created, parameters, extensions, outdated_collations: outdated_collations.unwrap_or_default(), unavailable })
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
        state: &Snapshot<Deployed>,
        bound: NonZero<usize>,
    ) {
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { engine, on } = &instance.placed.hosting else { return None };
            requirements(instance.category, *engine)?;
            let host = self.machines.get(on.name())?.host.as_ref()?;
            matches!(host.docker, ssh::Docker::Available { .. }).then_some((on.name(), [(instance, *engine)]))
        });
        let grouped = zirbana::errors::grouped::<_, _, Vec<_>>(managed);
        let results = stream::iter(grouped)
            .map(async |(machine, instances)| {
                let available = async {
                    let connection = machines.get(machine).ok_or_else(|| DeploymentError::Unplaced { environment: machine.clone() })?;
                    let docker = Docker::connect(Host::from(connection))?;
                    let observed = docker.observe_project(project, bound).await?;
                    let memory = match self.machines.get(machine).and_then(|held| Some(&held.host.as_ref()?.docker)) {
                        Some(ssh::Docker::Available { memory_bytes, .. }) => *memory_bytes,
                        _ => None,
                    };
                    let servers = instances.iter().filter(|(_, engine)| *engine == ServiceEngine::Postgres).count();
                    let host = Machine { project, state, settings, docker, observed, memory: (memory, servers), bound };
                    let results =
                        stream::iter(instances).map(async |(instance, engine)| (instance.name().clone(), host.service(instance, engine).await)).buffered(bound.get()).collect::<Vec<_>>().await;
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
