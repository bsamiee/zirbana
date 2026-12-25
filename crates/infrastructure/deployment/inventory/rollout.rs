use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::postgres::{Setting, Structure};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{ServiceEngine, requirements};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::installation;
use zirbana_placement::selection::Role;
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_postgres::configuration::SettingChanges;
use zirbana_postgres::extensions::ExtensionChange;

use super::{Inventory, Reached, each};
use crate::changes::Live;
use crate::containers::pinned;
use crate::plan::Planner;
use crate::services::ServiceTarget;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{self, DatabaseRequest, InstalledServer, Review, invalid};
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
    placement: &'host Placement,
    schemas: &'host SchemaInputs,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&bollard::models::ContainerInspectResponse> {
        self.observed.containers.iter().find(|held| {
            held.name.as_ref().is_some_and(|name| name.trim_start_matches('/') == unit)
                && held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true))
        })
    }

    async fn service(&self, instance: &Instance<InstancePlacement>, engine: ServiceEngine) -> Result<(Service, BTreeMap<Address, Live>, Vec<DeploymentError>), DeploymentError> {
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
        let is_compatible = answer(compatible, &mut failures) == Some(true);
        let captured = |share: &Share, structure: Option<&Structure>| structure.map_or(Some(None), |structure| self.schemas.get(target, &share.owner, structure).map(Some));
        let included = instance.shares.iter().filter(|share| self.placement.selection.role(&share.owner) == Some(Role::Included));
        let included = included.filter_map(|share| if let ShareKind::Database { structure, .. } = &share.kind { Some((&share.owner, captured(share, structure.as_ref())?)) } else { None }).collect::<BTreeMap<_, _>>();
        let requests = databases.into_iter().filter_map(|request| {
            let schema = included.get(request.owner)?.as_deref();
            Some(DatabaseRequest { schema, extensions: if is_compatible { request.extensions } else { BTreeMap::new() }, ..request })
        });
        let requests = requests.collect::<Vec<_>>();
        let service = stored.filter(|_| running.is_some() && desired.is_some()).map(|stored| ServiceTarget { docker: self.docker, project: self.project, stored, bound: self.bound });
        let server = service.map(ServiceTarget::postgres).transpose()?;
        let (parameters, reviewed) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(&installed.configuration()).await)),
            OptionFuture::from(service.map(|service| Box::pin(postgres::review(service, &requests)))),
        );
        let pull = answer(cached, &mut failures).map(|cached| !cached);
        let parameters = answer(parameters.transpose(), &mut failures).flatten();
        let (live, extensions, outdated) = match answer(reviewed.transpose(), &mut failures).flatten() {
            Some(Review { observed, live, failures: unread }) => {
                failures.extend(unread.into_iter().map(|(owner, error)| error.at(owner)));
                let outdated = observed.databases.into_iter().filter_map(|(name, held)| Some((name, held.outdated_collation?))).collect();
                (live, is_compatible.then_some(observed.extension_changes), outdated)
            }
            None if volume.is_none() => (requests.iter().map(|request| (request.owner.clone(), request.absent())).collect(), None, BTreeMap::new()),
            None => (requests.iter().map(|request| (request.owner.clone(), Live::unread("its server does not answer"))).collect(), None, BTreeMap::new()),
        };
        Ok((Service { image: image.reference, pull, running_image, volume, created, parameters, extensions, outdated_collations: outdated }, live, failures))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn rollout(&mut self, planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, schemas: &SchemaInputs, state: &Snapshot) {
        let (project, settings, bound) = (&planner.operator.project, &planner.named.postgres, planner.bound);
        let servers = placement.resources.instances.iter().filter(|instance| instance.placed.engine() == Some(ServiceEngine::Postgres)).filter_map(|instance| instance.placed.machine()).counts();
        let managed = placement.resources.instances.iter().filter_map(|instance| {
            let (engine, on) = instance.placed.engine().zip(instance.placed.machine())?;
            requirements(instance.category, engine)?;
            let memory = (self.machines.get(on.name())?.host.as_ref()?.docker.as_ref().ok()?.memory_bytes, servers.get(on).copied().unwrap_or_default());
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
