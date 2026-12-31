use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::{names::Name, quantities::Size, reference::Address};
use zirbana_object_storage::container::DiskSpace;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_postgres::docker::{Configuration, Storage};
use zirbana_postgres::{configuration::SettingChanges, extensions::ExtensionChange};

use super::Findings;
use crate::DeploymentError;
use crate::host::each;
use crate::machines::hosts::Engine;
use crate::network::connectivity::Connectivity;
use crate::plan::Draft;
use crate::services::members::Attendance;
use crate::services::postgres::indexes::OutdatedIndexes;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::{self, Review, invalid};
use crate::services::{ServiceTarget, drafted, object_storage};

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
            if !parameters.after_replay.is_empty() {
                write!(f, ", restart to lower {} once it has replayed the restart of its writer", parameters.after_replay.iter().format(", "))?;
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

struct Host<'host> {
    draft: &'host Draft<'host>,
    connectivity: &'host Connectivity<'host>,
    exchange: &'host MessageExchange,
    on: &'host Name,
    engine: &'host Engine,
    memory: Option<Size>,
}

impl Host<'_> {
    async fn service(&self, instance: &Instance<Hosting>, engine: ServiceEngine) -> Result<(Service, Findings), DeploymentError> {
        let Self { draft, connectivity: Connectivity { placement, state, .. }, on, engine: Engine { docker, observed, .. }, memory, .. } = *self;
        let (project, target, address) = (&draft.project, instance.name(), instance.address());
        let unit = project.container_name(target);
        let (stored, server) = (state.services.stored(target).ok(), state.services.member(target, Some(on)).ok());
        let is_writer = state.writer_of(instance).is_none_or(|writer| writer.name() == on);
        let mounted = server.and_then(|server| Some(server.member.volume.as_ref()?.volume.clone()));
        let named = instance.volume.as_ref().map(|volume| mounted.unwrap_or_else(|| crate::containers::volumes::name(project, &state.volumes, volume)));
        let volume_name = named.as_deref().unwrap_or(&unit);
        let volume = observed.volumes.iter().find(|volume| volume.name == volume_name);
        let created = volume.and_then(crate::state::volumes::created);
        let volume = volume.map(|volume| volume.name.clone());
        let running = observed.running(&unit);
        let running_image = running.and_then(|container| container.inspection.image.clone());
        let unsupported = invalid(target);
        let (image, desired) = match instance.postgres_installation().map_err(&unsupported)? {
            Some(requested) => {
                let installed = match (volume.as_ref(), stored.and_then(|record| record.instance.cluster()).map(|cluster| &cluster.installation)) {
                    (Some(_), recorded) | (None, recorded @ Some(_)) => requested.preserving(recorded).map_err(&unsupported)?,
                    (None, None) => requested,
                };
                let installed = postgres::configuration(&installed, &instance.settings, memory, Storage::Durable).map_err(&unsupported)?;
                let follows = server.is_some_and(|server| server.member.slot.is_some());
                let attended = OptionFuture::from(follows.then(async || Attendance::read(&docker.host().machine, project, target).await)).await.transpose()?.flatten();
                let membership = attended.map(|attended| attended.server.membership);
                (installed.image.clone(), Some(Configuration { archiving: draft.artifacts.archiving.get(target).cloned(), membership, ..installed }))
            }
            None => {
                let source = Instance { hosting: engine, shares: Vec::new(), ..instance.clone() };
                (drafted(docker, &source, memory)?.first().image.clone(), None)
            }
        };
        let digest = image.digest.to_string();
        let running_manifest = running.and_then(|container| container.inspection.image_manifest_descriptor.as_ref()?.digest.as_deref());
        let holds = async |name: &str| docker.image(name, None).await.map(|held| held.is_some_and(|held| held.has_digest(&image.digest)));
        let native = async {
            match (engine, running_manifest, running_image.as_deref()) {
                (ServiceEngine::Postgres, Some(manifest), _) if manifest == digest => Ok(true),
                (ServiceEngine::Postgres, _, Some(image_id)) => holds(image_id).await,
                _ => Ok(false),
            }
        };
        let (cached, compatible) = tokio::join!(holds(image.digest.as_ref()), native);
        let mut findings = Findings::default();
        let is_compatible = findings.settle(address.clone(), compatible).unwrap_or_default();
        let serving = server.filter(|_| running.is_some()).map(|stored| ServiceTarget { docker, stored });
        let (service, store) = (serving.filter(|_| desired.is_some()), serving.filter(|_| matches!(engine, ServiceEngine::Seaweedfs | ServiceEngine::Rustfs)));
        let reached = match service {
            Some(target) => postgres::Reached::Serving { target, is_compatible },
            None if volume.is_none() => postgres::Reached::New,
            None => postgres::Reached::Silent("its server does not run"),
        };
        let is_included = |owner: &Address| placement.selection.includes(owner);
        let server = service.map(ServiceTarget::postgres).transpose()?;
        let (parameters, reviewed, stored, disk) = tokio::join!(
            OptionFuture::from(server.zip(desired.as_ref()).map(async |(live, installed)| live.setting_changes(installed).await)),
            OptionFuture::from(is_writer.then(|| Review::of(instance, self.exchange, &draft.artifacts.schemas, state, &is_included, reached))),
            OptionFuture::from(store.map(|store| object_storage::review(store, instance, state, &is_included))),
            OptionFuture::from(store.map(object_storage::disk_space)),
        );
        let disk = findings.settle(address.clone(), disk.transpose()).flatten();
        let pull = findings.settle(address.clone(), cached).map(|cached| !cached);
        let parameters = findings.settle(address.clone(), parameters.transpose()).flatten();
        let Review { observed, observations, outdated_indexes, failures } = findings.settle(address.clone(), reviewed.transpose()).flatten().unwrap_or_default();
        let stored = findings.settle(address, stored.transpose()).flatten();
        findings.extend(stored.into_iter().flatten());
        findings.extend(observations);
        findings.extend(failures);
        let extensions = service.filter(|_| is_compatible).map(|_| observed.extension_changes);
        let unresolved = instance.shares.iter().filter_map(|share| Some((share.object().to_owned(), state.maintenance.get(&share.owner)?.unresolved.clone())));
        let unresolved_maintenance = unresolved.filter(|(_, reasons)| !reasons.is_empty()).collect();
        let outdated_collations = observed.databases.into_iter().filter_map(|(name, database)| Some((name, database.outdated_collation?))).collect();
        let service = Service { image: image.reference.whole(), pull, running_image, volume, created, disk, parameters, extensions, outdated_collations, outdated_indexes, unresolved_maintenance };
        Ok((service, findings))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(crate) async fn servers(&self, connectivity: &Connectivity<'_>, exchange: &MessageExchange) -> (Findings, Vec<(Name, Name, Service)>) {
        let Connectivity { placement, state, .. } = connectivity;
        let members = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (instance, on)));
        let managed = members.filter_map(|(instance, on)| {
            let memory = placement.memory.get(&instance.address()).and_then(|budgets| budgets.get(on)).copied();
            let engine = self.machines.get(on.name())?.engine.as_ref()?;
            Some((instance, instance.hosting.engine()?, Host { draft: self, connectivity, exchange, on: on.name(), engine, memory }))
        });
        let served = each(managed, self.run.parallel, async |(instance, engine, host)| (instance, host.on, Box::pin(host.service(instance, engine)).await)).await;
        let mut findings = Findings::default();
        let services = served.into_iter().filter_map(|(instance, on, review)| {
            let (service, others) = findings.settle(instance.address(), review)?;
            findings.extend([others]);
            Some((on.clone(), instance.name().clone(), service))
        });
        let services = services.collect();
        let is_new = |address: &Address| state.record(address).is_none_or(|record| record.current.is_none()) && !self.inventory.observations.contains_key(address) && !findings.observes(address);
        let first = self.artifacts.schemas.first().filter(|(owner, _)| is_new(owner)).map(|(owner, observation)| (owner.clone(), observation)).collect::<Vec<_>>();
        findings.extend(first);
        (findings, services)
    }
}
