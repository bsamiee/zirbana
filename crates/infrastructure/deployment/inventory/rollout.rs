use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::names::Name;
use zirbana::resource::postgres::Setting;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::installation;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_postgres::configuration::SettingChanges;
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal};
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::{Endpoints, PostgresError, Server, ServerSpec};

use super::{Inventory, Reached};
use crate::containers::pinned;
use crate::services::ServiceTarget;
use crate::services::postgres::{DatabaseRequest, InstalledServer, invalid, passwords, recorded_roles};
use crate::state::Snapshot;
use crate::{DeploymentError, RecordError};

// --- [MODELS] --------------------------------------------------------------------------

#[skip_serializing_none]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub(crate) image: String,
    pull: Option<bool>,
    running_image: Option<String>,
    pub(crate) volume: Option<String>,
    pub(crate) created: Option<jiff::Timestamp>,
    parameters: Option<SettingChanges>,
    extensions: Option<BTreeMap<String, Vec<ExtensionChange>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outdated_collations: BTreeMap<String, String>,
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let image = match self.pull {
            Some(true) => "pull",
            Some(false) => "cached",
            None => "unknown cache identity for",
        };
        write!(f, "{image} {}", self.image)?;
        self.volume.iter().try_for_each(|volume| write!(f, ", reuse volume {volume}"))?;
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
        self.outdated_collations.iter().try_for_each(|(database, version)| write!(f, "\n    {database} rebuild text indexes sorted by collation version {version}"))
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

struct Machine<'host> {
    project: &'host Project,
    state: &'host Snapshot,
    settings: &'host BTreeMap<String, Setting>,
    docker: &'host Docker,
    observed: &'host Observation,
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

    async fn service(&self, instance: &Instance<InstancePlacement>, engine: ServiceEngine) -> Result<(Service, Vec<DeploymentError>), DeploymentError> {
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
            ShareKind::Database { extensions, settings, limits, .. } => Some((extensions, DatabaseRequest::new(share, (extensions, settings), *limits))),
            _ => None,
        });
        let (requested, databases): (Vec<_>, Vec<_>) = databases.unzip();
        let unsupported = invalid(target);
        let (image, desired) = match engine {
            ServiceEngine::Postgres => {
                let requested = installation(databases.iter().map(|database| database.native_name).zip(requested)).map_err(&unsupported)?;
                let installed = match &volume {
                    Some(_) => requested.preserving(stored.and_then(|record| record.instance.postgres.as_deref())).map_err(&unsupported)?,
                    None => requested,
                };
                let installed = InstalledServer::new(&installed, self.settings, self.memory).map_err(&unsupported)?;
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
        let mut failures = Vec::new();
        let known = stored.filter(|_| answer(compatible, &mut failures) == Some(true));
        let server =
            stored.filter(|_| running.is_some() && desired.is_some()).map(|stored| ServiceTarget { docker: self.docker, project: self.project, stored, bound: self.bound }.postgres()).transpose()?;
        let (parameters, proposed) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(&installed.configuration()).await)),
            OptionFuture::from(known.zip(server).map(async |(record, live)| {
                let specs = databases.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
                let recorded = recorded_roles(&databases, record.instance);
                let spec = ServerSpec { databases: &specs, logins: &[], recorded: &recorded };
                let direct = Server { endpoints: Endpoints { pooler: None, ..live.endpoints }, ..live };
                direct.observe(&spec, &passwords(record.instance)).await.map_err(DeploymentError::from)
            })),
        );
        let pull = answer(cached, &mut failures).map(|cached| !cached);
        let parameters = answer(parameters.transpose(), &mut failures).flatten();
        let proposed = answer(proposed.transpose(), &mut failures).flatten();
        let (extensions, outdated) = proposed
            .map(|(live, unread)| {
                let stated =
                    databases.iter().filter(|request| request.acquisition != Acquisition::Create && !(live.databases.contains_key(request.native_name) || unread.contains_key(request.native_name)));
                failures.extend(stated.map(|request| DeploymentError::from(PostgresError::from(DatabaseRefusal::Absent { database: request.native_name.to_owned() })).at(request.owner.clone())));
                failures.extend(unread.into_values().map(DeploymentError::from));
                (live.extension_changes, live.databases.into_iter().filter_map(|(name, held)| Some((name, held.outdated_collation?))).collect())
            })
            .unzip();
        Ok((Service { image: image.reference, pull, running_image, volume, created, parameters, extensions, outdated_collations: outdated.unwrap_or_default() }, failures))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn rollout(
        &mut self,
        project: &Project,
        placement: &Placement,
        settings: &BTreeMap<String, Setting>,
        machines: &BTreeMap<Name, Reached>,
        state: &Snapshot,
        bound: NonZero<usize>,
    ) {
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { engine, on } = &instance.placed.hosting else { return None };
            requirements(instance.category, *engine)?;
            let host = self.machines.get(on.name())?.host.as_ref()?;
            host.docker.is_ok().then_some((on, [(instance, *engine)]))
        });
        let grouped = zirbana::errors::grouped::<_, _, Vec<_>>(managed);
        let results = stream::iter(grouped)
            .map(async |(machine, instances)| {
                let available = async {
                    let reached = machines.get(machine.name()).and_then(|reached| reached.engine.as_ref());
                    let (docker, _, observed) = reached.ok_or_else(|| DeploymentError::Unplaced { environment: machine.name().clone() })?;
                    let memory = self.machines.get(machine.name()).and_then(|held| held.host.as_ref()?.docker.as_ref().ok()?.memory_bytes);
                    let servers = instances.iter().filter(|(_, engine)| *engine == ServiceEngine::Postgres).count();
                    let host = Machine { project, state, settings, docker, observed, memory: (memory, servers), bound };
                    let results = stream::iter(instances).map(async |(instance, engine)| (instance, Box::pin(host.service(instance, engine)).await)).buffered(bound.get()).collect::<Vec<_>>().await;
                    Ok::<_, DeploymentError>(results)
                }
                .await;
                (machine, available)
            })
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await;
        for (machine, services) in results {
            let mut plans = BTreeMap::new();
            for (instance, service) in self.settle(machine, services).into_iter().flatten() {
                if let Some((service, failures)) = self.settle(instance.address(), service) {
                    self.failures.extend(failures.into_iter().map(|error| error.at(instance.address())));
                    plans.insert(instance.name().clone(), service);
                }
            }
            if let Some(target) = self.machines.get_mut(machine.name()) {
                target.services = plans;
            }
        }
    }
}

fn answer<T>(observation: Result<T, impl Into<DeploymentError>>, failures: &mut Vec<DeploymentError>) -> Option<T> { observation.map_err(|error| failures.push(error.into())).ok() }
