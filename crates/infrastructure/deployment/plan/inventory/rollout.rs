use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::{names::Name, quantities::Size, reference::Address, values::SettingValue};
use zirbana_docker::containers::Container;
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_object_storage::container::DiskSpace;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_placement::{placement::Placement, selection::Role};
use zirbana_postgres::docker::{Configuration, Storage, sample};
use zirbana_postgres::{configuration::SettingChanges, extensions::ExtensionChange, pgbackrest::Archiving, replication::DefaultLimits};

use super::{Inventory, each};
use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::machines::hosts::{Engine, Reached};
use crate::plan::Planner;
use crate::services::members::{Attendance, Limits, machine_of};
use crate::services::postgres::indexes::OutdatedIndexes;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{self, Review, invalid};
use crate::services::{ServiceTarget, drafted, object_storage};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub(crate) image: String,
    pull: Option<bool>,
    running_image: Option<String>,
    pub(crate) volume: Option<String>,
    #[schemars(with = "Option<String>")]
    pub(crate) created: Option<jiff::Timestamp>,
    disk: Option<DiskSpace>,
    parameters: Option<SettingChanges>,
    extensions: Option<BTreeMap<String, Vec<ExtensionChange>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outdated_collations: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outdated_indexes: BTreeMap<String, OutdatedIndexes>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    unresolved_maintenance: BTreeMap<String, BTreeSet<String>>,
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
        self.disk.iter().try_for_each(|disk| write!(f, ", {disk}"))?;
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
                let dependency = if change.is_dependency { " (dependency)" } else { "" };
                write!(f, "\n    {database} {} {previous} → {}{dependency}", change.name, change.version)
            })
        })?;
        self.outdated_collations.iter().try_for_each(|(database, version)| write!(f, "\n    {database} rebuild text indexes sorted by collation version {version}"))?;
        self.outdated_indexes.iter().try_for_each(|(database, indexes)| write!(f, "\n    {database} `reindex` rebuilds {indexes}"))?;
        self.unresolved_maintenance.iter().try_for_each(|(database, reasons)| reasons.iter().try_for_each(|reason| write!(f, "\n    {database} maintenance {reason}")))
    }
}

pub(crate) struct Served<'plan> {
    instance: &'plan Instance<Hosting>,
    on: &'plan Name,
    review: Result<(Service, BTreeMap<Address, ResourceObservation>, Vec<DeploymentError>), DeploymentError>,
}

struct Machine<'host> {
    project: &'host Project,
    state: &'host Snapshot,
    exchange: &'host MessageExchange,
    settings: &'host BTreeMap<String, SettingValue>,
    archiving: &'host BTreeMap<Name, Archiving>,
    docker: &'host Docker,
    observed: &'host Observation,
    memory: Option<Size>,
    bound: NonZero<usize>,
    placement: &'host Placement,
    schemas: &'host SchemaInputs,
}

impl Machine<'_> {
    fn running(&self, unit: &str) -> Option<&Container> { self.observed.containers.iter().find(|held| *held.name == *unit && held.is_running()) }

    async fn service(&self, instance: &Instance<Hosting>, (engine, on): (ServiceEngine, &Name)) -> Result<(Service, BTreeMap<Address, ResourceObservation>, Vec<DeploymentError>), DeploymentError> {
        let target = instance.name();
        let unit = self.project.container_name(target);
        let (stored, server) = (self.state.services.stored(target).ok(), self.state.services.member(target, Some(on)).ok());
        let is_writer = self.state.writer_of(instance).is_none_or(|writer| writer.name() == on);
        let mounted = server.and_then(|server| Some(server.member.volume.as_ref()?.volume.clone()));
        let named = instance.volume.as_ref().map(|volume| mounted.unwrap_or_else(|| crate::containers::volumes::name(self.project, &self.state.volumes, volume)));
        let volume_name = named.as_deref().unwrap_or(&unit);
        let volume = self.observed.volumes.iter().find(|volume| volume.name == volume_name);
        let created = volume.and_then(crate::state::volumes::created);
        let volume = volume.map(|held| held.name.clone());
        let running = self.running(&unit);
        let running_image = running.and_then(|held| held.inspection.image.clone());
        let unsupported = invalid(target);
        let (image, desired) = match instance.postgres_installation().map_err(&unsupported)? {
            Some(requested) => {
                let installed = match (volume.as_ref(), stored.and_then(|record| record.instance.cluster()).map(|cluster| &cluster.installation)) {
                    (Some(_), held) | (None, held @ Some(_)) => requested.preserving(held).map_err(&unsupported)?,
                    (None, None) => requested,
                };
                let installed = postgres::configuration(&installed, &instance.startup(self.settings), self.memory, Storage::Durable).map_err(&unsupported)?;
                let follows = server.is_some_and(|server| server.member.slot.is_some());
                let attended = OptionFuture::from(follows.then(async || Attendance::read(&machine_of(self.docker), self.project, target).await)).await.transpose()?.flatten();
                let limits = OptionFuture::from(running.filter(|_| follows).map(async |held| sample::<DefaultLimits>(self.docker, &held.id).await)).await.transpose()?;
                let settings = limits.map_or_else(|| installed.settings.clone(), |DefaultLimits(limits)| Limits::Default(limits).settings(&installed.settings));
                let membership = attended.map(|attended| attended.server.membership);
                (installed.image.clone(), Some(Configuration { archiving: self.archiving.get(target).cloned(), settings, membership, ..installed }))
            }
            None => {
                let source = Instance { hosting: engine, shares: Vec::new(), ..instance.clone() };
                (drafted((self.docker, self.project), &source, self.memory, self.bound)?.first().image.clone(), None)
            }
        };
        let digest = image.digest.to_string();
        let running_manifest = running.and_then(|held| held.inspection.image_manifest_descriptor.as_ref()?.digest.as_deref());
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
        let service = server.filter(|_| running.is_some() && desired.is_some()).map(|stored| ServiceTarget { docker: self.docker, project: self.project, stored, bound: self.bound });
        let reached = match service {
            Some(service) => postgres::Reached::Serving(service),
            None if volume.is_none() => postgres::Reached::New,
            None => postgres::Reached::Silent("its server does not run"),
        };
        let is_included = |owner: &Address| self.placement.selection.role(owner) == Some(Role::Included);
        let stores = matches!(engine, ServiceEngine::Seaweedfs | ServiceEngine::Rustfs);
        let store = server.filter(|_| running.is_some() && stores).map(|stored| ServiceTarget { docker: self.docker, project: self.project, stored, bound: self.bound });
        let server = service.map(ServiceTarget::postgres).transpose()?;
        let (parameters, reviewed, stored, disk) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(installed).await)),
            OptionFuture::from(is_writer.then(|| Review::of(instance, self.exchange.server(target), (self.schemas, self.state), is_compatible, &is_included, reached))),
            OptionFuture::from(store.map(|store| object_storage::review(store, instance, self.state, &is_included))),
            OptionFuture::from(store.map(object_storage::disk_space)),
        );
        let disk = answer(disk.transpose(), &mut failures).flatten();
        let (unreviewed, shares): (Vec<_>, Vec<_>) = answer(stored.transpose(), &mut failures).flatten().into_iter().flatten().partition_map(|(owner, review)| match review {
            Ok(observation) => Either::Right((owner, observation)),
            Err(error) => Either::Left((owner, error)),
        });
        let pull = answer(cached, &mut failures).map(|cached| !cached);
        let parameters = answer(parameters.transpose(), &mut failures).flatten();
        let Review { observed, observations, outdated_indexes, failures: unread } = answer(reviewed.transpose(), &mut failures).flatten().unwrap_or_default();
        failures.extend(unread.into_iter().chain(unreviewed).map(|(owner, error)| error.at(owner)));
        let observations = observations.into_iter().chain(shares).collect();
        let extensions = service.filter(|_| is_compatible).map(|_| observed.extension_changes);
        let unresolved = instance.shares.iter().filter_map(|share| Some((share.object().to_owned(), self.state.maintenance.get(&share.owner)?.unresolved.clone())));
        let unresolved_maintenance = unresolved.filter(|(_, reasons)| !reasons.is_empty()).collect();
        let outdated = observed.databases.into_iter().filter_map(|(name, held)| Some((name, held.outdated_collation?))).collect();
        Ok((
            Service { image: image.reference.whole(), pull, running_image, volume, created, disk, parameters, extensions, outdated_collations: outdated, outdated_indexes, unresolved_maintenance },
            observations,
            failures,
        ))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn servers<'plan>(
    planner: &Planner<'_>,
    placement: &'plan Placement,
    machines: &BTreeMap<Name, Reached>,
    (schemas, archiving): (&SchemaInputs, &BTreeMap<Name, Archiving>),
    (state, exchange): (&Snapshot, &MessageExchange),
) -> Vec<Served<'plan>> {
    let (project, settings, bound) = (&planner.operator.project, &planner.named.postgres, planner.bound);
    let members = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (instance, on)));
    let managed = members.filter_map(|(instance, on)| {
        let engine = instance.hosting.engine()?;
        let memory = placement.memory.get(&instance.address()).and_then(|budgets| budgets.get(on)).copied();
        let Engine { docker, observed, .. } = machines.get(on.name())?.engine.as_ref()?;
        Some((instance, engine, on, Machine { project, state, exchange, settings, archiving, docker, observed, memory, bound, placement, schemas }))
    });
    each(managed, bound, async |(instance, engine, on, host)| Served { instance, on: on.name(), review: Box::pin(host.service(instance, (engine, on.name()))).await }).await
}

impl Inventory {
    pub(crate) fn serve(&mut self, servers: Vec<Served<'_>>, schemas: &SchemaInputs, state: &Snapshot) {
        for Served { instance, on, review } in servers {
            let Some((service, observations, failures)) = self.settle(instance.address(), review) else { continue };
            self.failures.extend(failures.into_iter().map(|error| if let DeploymentError::At { .. } = error { error } else { error.at(instance.address()) }));
            self.observations.extend(observations);
            if let Some(machine) = self.machines.get_mut(on) {
                machine.services.insert(instance.name().clone(), service);
            }
        }
        let is_new = |address: &Address| state.record(address).is_none_or(|record| record.current.is_none());
        let first = schemas.first().filter(|(owner, _)| is_new(owner) && !self.observations.contains_key(*owner)).map(|(owner, observation)| (owner.clone(), observation)).collect::<Vec<_>>();
        self.observations.extend(first);
    }
}

fn answer<T>(observation: Result<T, impl Into<DeploymentError>>, failures: &mut Vec<DeploymentError>) -> Option<T> { observation.map_err(|error| failures.push(error.into())).ok() }
