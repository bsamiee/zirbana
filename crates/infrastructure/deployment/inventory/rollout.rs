use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::Address;
use zirbana::resource::postgres::Setting;
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::installation;
use zirbana_placement::selection::Role;
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement, ShareKind};
use zirbana_postgres::configuration::SettingChanges;
use zirbana_postgres::extensions::ExtensionChange;

use super::{Inventory, Reached, each};
use crate::changes::Live;
use crate::containers::pinned;
use crate::plan::Planner;
use crate::services::ServiceTarget;
use crate::services::postgres::indexes::OutdatedIndexes;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{self, DatabaseRequest, InstalledServer, Review, invalid};
use crate::state::Snapshot;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outdated_indexes: BTreeMap<String, OutdatedIndexes>,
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
        self.outdated_collations.iter().try_for_each(|(database, version)| write!(f, "\n    {database} rebuild text indexes sorted by collation version {version}"))?;
        self.outdated_indexes.iter().try_for_each(|(database, indexes)| write!(f, "\n    {database} `reindex` rebuilds {indexes}"))
    }
}

// --- [SERVICES]

struct Machine<'host> {
    project: &'host Project,
    state: &'host Snapshot,
    settings: &'host BTreeMap<String, Setting>,
    docker: &'host Docker,
    observed: &'host Observation,
    memory: Option<Size>,
    bound: NonZero<usize>,
    placement: &'host Placement,
    schemas: &'host SchemaInputs,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&bollard::models::ContainerInspectResponse> { self.observed.containers.iter().find(|held| name_of(held) == Some(unit) && is_running(held)) }

    async fn service(&self, instance: &Instance<InstancePlacement>, engine: ServiceEngine) -> Result<(Service, BTreeMap<Address, Live>, Vec<DeploymentError>), DeploymentError> {
        let target = instance.name();
        let unit = self.project.container_name(target);
        let stored = self.state.services.stored(target).ok();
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
        let (cached, compatible) = tokio::join!(holds(image.digest.as_ref()), native);
        let mut failures = Vec::new();
        let is_compatible = answer(compatible, &mut failures) == Some(true);
        let service = stored.filter(|_| running.is_some() && desired.is_some()).map(|stored| ServiceTarget { docker: self.docker, project: self.project, stored, bound: self.bound });
        let reached = match service {
            Some(service) => postgres::Reached::Serving(service),
            None if volume.is_none() => postgres::Reached::New,
            None => postgres::Reached::Silent("its server does not run"),
        };
        let is_included = |owner: &Address| self.placement.selection.role(owner) == Some(Role::Included);
        let server = service.map(ServiceTarget::postgres).transpose()?;
        let (parameters, reviewed) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(&installed.configuration()).await)),
            Review::of(instance, (self.schemas, self.state), is_compatible, is_included, reached),
        );
        let pull = answer(cached, &mut failures).map(|cached| !cached);
        let parameters = answer(parameters.transpose(), &mut failures).flatten();
        let Review { observed, live, outdated_indexes, failures: unread } = answer(reviewed, &mut failures).unwrap_or_default();
        failures.extend(unread.into_iter().map(|(owner, error)| error.at(owner)));
        let extensions = service.filter(|_| is_compatible).map(|_| observed.extension_changes);
        let outdated = observed.databases.into_iter().filter_map(|(name, held)| Some((name, held.outdated_collation?))).collect();
        Ok((Service { image: image.reference, pull, running_image, volume, created, parameters, extensions, outdated_collations: outdated, outdated_indexes }, live, failures))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn rollout(&mut self, planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, schemas: &SchemaInputs, state: &Snapshot) {
        let (project, settings, bound) = (&planner.operator.project, &planner.named.postgres, planner.bound);
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let (engine, on) = instance.placed.engine().zip(instance.placed.machine())?;
            requirements(instance.category, engine)?;
            let capacity = self.machines.get(on.name())?.host.as_ref()?.docker.as_ref().ok()?.memory_bytes;
            let memory = placement.service_memory(&instance.address(), capacity.and_then(NonZero::new).map(Size));
            let (docker, _, observed) = machines.get(on.name())?.engine.as_ref()?;
            Some((instance, engine, on, Machine { project, state, settings, docker, observed, memory, bound, placement, schemas }))
        });
        let seen = each(managed, bound, async |(instance, engine, on, host)| (instance, on, Box::pin(host.service(instance, engine)).await)).await;
        for (instance, on, service) in seen {
            let Some((service, live, failures)) = self.settle(instance.address(), service) else { continue };
            self.failures.extend(failures.into_iter().map(|error| if let DeploymentError::At { .. } = error { error } else { error.at(instance.address()) }));
            self.live.extend(live);
            if let Some(machine) = self.machines.get_mut(on.name()) {
                machine.services.insert(instance.name().clone(), service);
            }
        }
        let is_new = |address: &Address| state.record(address).is_none_or(|record| record.standing.is_none());
        let first = schemas.first().filter(|(owner, _)| is_new(owner) && !self.live.contains_key(*owner)).map(|(owner, live)| (owner.clone(), live)).collect::<Vec<_>>();
        self.live.extend(first);
    }
}

fn answer<T>(observation: Result<T, impl Into<DeploymentError>>, failures: &mut Vec<DeploymentError>) -> Option<T> { observation.map_err(|error| failures.push(error.into())).ok() }
