use core::iter;
use std::collections::{BTreeMap, HashMap};

use futures::TryStreamExt;
use hmac_sha256::Hash;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::daemon::{Binary, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Target;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_postgres::installation::Installation;
use zirbana_registry::PinnedImage;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::Builds;
use crate::containers::pinned;
use crate::host::Host;
use crate::inventory::Inventory;
use crate::network::Topology;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Works {
    pub known: BTreeMap<Address, Value>,
    pub key: SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Works {
    pub(super) async fn read(
        (document, named, host): (&Document, &Environment, &Host),
        placement: &Placement,
        (inventory, images): (&Inventory, &HashMap<Reference, PinnedImage>),
        (builds, schemas): (&Builds<'_>, &SchemaInputs),
        (state, secrets, key): (&Snapshot, &BTreeMap<String, SecretString>, SecretString),
    ) -> Result<Self, DeploymentError> {
        let sealed = |value: Value| Fingerprint::of(&(key.expose_secret(), value)).map(|digest| digest.to_string());
        let image = |reference: &Reference| images.get(reference).map(|image| image.reference.clone());
        let platform = |machine: &Name| inventory.machines.get(machine).and_then(|held| held.architectures().iter().exactly_one().ok()).map(|architecture| format!("linux/{architecture}"));
        let mut known = BTreeMap::new();
        for app in &document.apps {
            let source = match &app.source {
                Source::Image(source) => json!({ "image": image(source.reference()) }),
                Source::Base(_) | Source::Files(_) if let Some((_, restored)) = builds.restored.get(app.id.name()) => json!({ "image": restored.values().next().map(|held| held.digest.to_string()) }),
                Source::Base(_) | Source::Files(_) => match builds.planned.get(app.id.name()).and_then(Option::as_ref) {
                    Some(planned) => json!({ "source": planned.capture.to_string() }),
                    None => json!({ "checkout": builds.sources.as_ref().map(|sources| sources.tree().to_string()) }),
                },
            };
            let overrides = named.overrides.iter().find(|stated| stated.app == app.id);
            let configured = json!({ "stated": app.settings, "secrets": held(app, secrets), "overrides": overrides, "telemetry": named.telemetry.as_ref().or(document.telemetry.as_ref()) });
            known.insert(Address::from(&app.id).child(Segment::Artifacts), source);
            known.insert(Address::from(&app.id), json!({ "settings": sealed(configured)? }));
        }
        for instance in &placement.resources.instances {
            let Hosting::Machine { engine, .. } = &instance.placed.hosting else { continue };
            let service = installed(instance, state).ok().flatten().map_or_else(|| engine.image().clone(), |installation| zirbana_placement::postgres::image(&installation));
            let settings = (*engine == ServiceEngine::Postgres).then_some(&named.postgres);
            known.insert(instance.address().child(Segment::Runtime), json!({ "image": pinned(&service).reference, "major": instance.placed.major, "settings": settings }));
        }
        known.extend(schemas.digests().map(|schema| (schema.owner, json!({ "schema": schema.digest }))));
        for container in &placement.resources.containers {
            known.insert((&container.id).into(), json!({ "image": image(&container.image), "environment": sealed(serde_json::to_value(&container.env)?)? }));
        }
        for daemon in &placement.resources.daemons {
            let program = match &daemon.binary {
                Binary::Present => None,
                Binary::File(file) => Some(digest(&host.root.join(file)).await.map_err(|error| DeploymentError::from(error).at(Address::from(&daemon.id)))?),
            };
            known.insert((&daemon.id).into(), json!({ "digest": program, "platform": platform(daemon.on.name()), "environment": sealed(serde_json::to_value(&daemon.env)?)? }));
        }
        let engine = hex::encode(host.engine.digest().await?);
        for machine in named.machines.iter().map(|machine| machine.id.name()) {
            let here = placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
            let messaging = here.clone().flat_map(|instance| &instance.shares).filter(|share| share.kind.messages().next().is_some()).map(|share| &share.owner).collect::<Vec<_>>();
            let archived =
                here.filter(|instance| matches!(instance.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. })).flat_map(|instance| &instance.shares).map(|share| &share.owner);
            let archived = archived.collect::<Vec<_>>();
            let program = |duty: &str, stated: Value| {
                let address = Address::from(Segment::Machine(machine.clone())).child(Segment::Daemon(duty.parse().ok()?));
                Some((address, json!({ "command": crate::worker::Duty::command(), "digest": engine, "platform": platform(machine), "scope": "system", "for": stated })))
            };
            known.extend(program(OUTBOX_RELAY, json!(messaging)).filter(|_| !messaging.is_empty()));
            let backups = named.backup.as_ref().and_then(|backups| Some((backups.store.name(), backups.schedule?))).filter(|_| !archived.is_empty());
            known.extend(backups.and_then(|(store, schedule)| program("backup", json!({ "databases": archived, "every": schedule.every, "keep": schedule.keep, "store": store }))));
        }
        Ok(Self { known, key })
    }
}

fn held<'held>(app: &App, secrets: &'held BTreeMap<String, SecretString>) -> BTreeMap<String, Option<&'held str>> {
    let named = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| app_variable(&app.id, key));
    named.map(|name| (name.to_string(), secrets.get(name.as_ref()).map(ExposeSecret::expose_secret))).collect()
}

async fn digest(file: &std::path::Path) -> std::io::Result<String> {
    let hash = ReaderStream::new(fs_err::tokio::File::open(file).await?).try_fold(Hash::new(), async |mut hash, bytes| {
        hash.update(bytes);
        Ok(hash)
    });
    Ok(hex::encode(hash.await?.finalize()))
}

pub(crate) fn installed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.contents.record.instances.get(instance.name()).and_then(|held| held.postgres.as_deref());
    let requested = instance.placed.machine().and_then(|_| instance.postgres_installation().transpose()).transpose();
    let installation = requested.and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    installation.map_err(crate::services::postgres::invalid(instance.name()))
}

pub(super) fn unusable(placement: &Placement, state: &Snapshot, topology: &Topology<'_>) -> Vec<DeploymentError> {
    let instances = &placement.resources.instances;
    let moved = instances.iter().filter_map(|instance| {
        let on = instance.placed.machine()?;
        let prior = state.contents.volumes.get(instance.name()).filter(|prior| *prior != on.name())?;
        let reason = format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name());
        Some((instance.address(), DeploymentError::Reported(reason)))
    });
    let (_, misplaced) = state.contents.record.clone().place(owned(placement));
    let invalid = instances.iter().filter_map(|instance| Some((instance.address(), installed(instance, state).err()?)));
    let refused = moved.chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).chain(invalid).chain(topology.unattachable());
    refused.map(|(owner, error): (Address, DeploymentError)| error.at(owner)).collect()
}

pub(crate) fn owned(placement: &Placement) -> impl Iterator<Item = (&Instance<InstancePlacement>, ServiceEngine)> {
    placement.resources.instances.iter().map(|instance| (instance, if let Hosting::Machine { engine, .. } = instance.placed.hosting { engine } else { ServiceEngine::Postgres }))
}

pub(super) fn concerns(reached: &Selection, is_placed: bool, named: &Environment, subject: &Subject) -> bool {
    let Subject::Declared(address) = subject else { return true };
    let is_reached = |held: &Address| matches!(reached.role(held), Some(Role::Included | Role::Required));
    let is_host = |machine: &Id<{ Kind::Machine }>| !is_placed || is_reached(&machine.into());
    let is_member = |network: &Vpc| address.segments().first() == Some(&Segment::Network(network.id.name().clone())) && network.subnets.iter().flat_map(|subnet| &subnet.machines).any(is_host);
    match address.segments() {
        [Segment::Environment(_), ..] => true,
        [Segment::Machine(_), ..] => !is_placed || iter::successors(Some(address.clone()), Address::parent).any(|above| is_reached(&above)),
        [Segment::Network(_), ..] => named.networks.iter().any(is_member),
        [Segment::Zone(_), ..] => named.routes.iter().any(|route| matches!(&route.target, Target::Declared(target) if is_reached(target))),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_), ..] =>
            named.assets().any(|asset| asset.address().contains(address) && asset.attachment().or(asset.machine()).is_some_and(is_host)),
        _ => iter::successors(Some(address.clone()), Address::parent).any(|above| is_reached(&above)),
    }
}
