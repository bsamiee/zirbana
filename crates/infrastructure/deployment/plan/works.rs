use std::collections::{BTreeMap, HashMap};

use futures::TryStreamExt;
use futures::future::join_all;
use hmac_sha256::Hash;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;
use zirbana::app::process::Trigger;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::app::{App, Setting};
use zirbana::daemon::{Binary, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Target;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};
use zirbana_postgres::installation::Installation;
use zirbana_registry::PinnedImage;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::Builds;
use crate::changes::{self, above, joined};
use crate::containers::pinned;
use crate::host::Host;
use crate::inventory::Inventory;
use crate::network::Topology;
use crate::operator::Operator;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Snapshot;
use crate::worker::Duty;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    (operator, named, host): (&Operator<'_>, &Environment, &Host),
    placement: &Placement,
    (inventory, images): (&Inventory, &HashMap<Reference, PinnedImage>),
    (builds, schemas): (&Builds<'_>, &SchemaInputs),
    (state, key): (&Snapshot, &SecretString),
) -> Result<BTreeMap<Address, Value>, DeploymentError> {
    let sealed = |value: Value| Fingerprint::of(&(key.expose_secret(), value)).map(|digest| digest.to_string());
    let image = |reference: &Reference| images.get(reference).map(|image| image.reference.clone());
    let platform = |machine: &Name| inventory.machines.get(machine).and_then(|held| held.architectures().iter().exactly_one().ok()).map(|architecture| format!("linux/{architecture}"));
    let resources = &placement.resources;
    let apps = operator.document.apps.iter().map(|app| {
        let name = app.id.name();
        let source = match (&app.source, builds.restored.get(name), builds.planned.get(name).and_then(Option::as_ref)) {
            (Source::Image(source), ..) => json!({ "image": image(source.reference()) }),
            (_, Some((_, restored)), _) => json!({ "image": restored.values().next().map(|held| held.digest.to_string()) }),
            (_, None, Some(planned)) => json!({ "source": planned.capture.to_string() }),
            (_, None, None) => json!({ "checkout": builds.sources.as_ref().map(|sources| sources.tree().to_string()) }),
        };
        let overrides = named.overrides.iter().find(|stated| stated.app == app.id);
        let telemetry = named.telemetry.as_ref().or(operator.document.telemetry.as_ref());
        let settings = sealed(json!({ "stated": app.settings, "secrets": held(app, &operator.held.names), "overrides": overrides, "telemetry": telemetry }))?;
        let runs = placement.processes.iter().filter(|run| run.process.app == app.id && !matches!(run.trigger, Trigger::Seed(_)));
        let configured = joined(source.clone(), json!({ "settings": settings }));
        Ok(runs.map(|run| (Address::from(&run.process), configured.clone())).chain([(Address::from(&app.id).child(Segment::Artifacts), source)]).collect::<Vec<_>>())
    });
    let services = resources.instances.iter().filter_map(|instance| {
        let service = service_image(instance, state)?;
        let settings = (instance.placed.engine() == Some(ServiceEngine::Postgres)).then_some(&named.postgres);
        Some((instance.address().child(Segment::Runtime), json!({ "image": pinned(&service).reference, "major": instance.placed.major, "settings": settings })))
    });
    let containers = resources.containers.iter().map(|container| {
        let environment = sealed(serde_json::to_value(&container.env)?)?;
        Ok((Address::from(&container.id), json!({ "image": image(&container.image), "environment": environment })))
    });
    let daemons = resources.daemons.iter().map(async |daemon| {
        let program = match &daemon.binary {
            Binary::Present => None,
            Binary::File(file) => Some(digest(&host.root.join(file)).await.map_err(|error| DeploymentError::from(error).at(&daemon.id))?),
        };
        Ok((Address::from(&daemon.id), json!({ "digest": program, "platform": platform(daemon.on.name()), "environment": sealed(serde_json::to_value(&daemon.env)?)? })))
    });
    let (engine, scheduled) = (hex::encode(host.engine.digest().await?), named.backup.as_ref().and_then(|backups| Some((backups.store.name(), backups.schedule?))));
    let duties = named.machines.iter().map(|machine| machine.id.name()).flat_map(|machine| {
        let here = resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        let messaging = here.clone().flat_map(|instance| &instance.shares).filter(|share| share.kind.messages().next().is_some()).map(|share| &share.owner).collect::<Vec<_>>();
        let archived = here.filter(|instance| instance.placed.engine() == Some(ServiceEngine::Postgres)).flat_map(|instance| &instance.shares).map(|share| &share.owner).collect::<Vec<_>>();
        let relayed = (!messaging.is_empty()).then(|| (OUTBOX_RELAY, json!(messaging)));
        let archiving = scheduled.filter(|_| !archived.is_empty());
        let archiving = archiving.map(|(store, schedule)| ("backup", json!({ "databases": archived, "every": schedule.every, "keep": schedule.keep, "store": store })));
        [relayed, archiving]
            .into_iter()
            .flatten()
            .filter_map(|(duty, stated)| {
                let work = json!({ "command": Duty::command(), "digest": engine, "platform": platform(machine), "scope": "system", "for": stated });
                Some((changes::machine(machine, Some(Segment::Daemon(duty.parse().ok()?))), work))
            })
            .collect::<Vec<_>>()
    });
    let schemas = schemas.digests().map(|schema| (schema.owner, json!({ "schema": schema.digest })));
    let apps = apps.collect::<Result<Vec<_>, serde_json::Error>>()?.into_iter().flatten();
    let containers = containers.collect::<Result<Vec<_>, serde_json::Error>>()?;
    let daemons = join_all(daemons).await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    Ok(apps.chain(services).chain(schemas).chain(containers).chain(daemons).chain(duties).collect())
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

pub(crate) fn service_image(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Option<ImageDigest> {
    let installed = installed(instance, state).ok().flatten().map(|installation| zirbana_placement::postgres::image(&installation));
    installed.or_else(|| Some(instance.placed.engine()?.image().clone()))
}

fn installed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.contents.record.instances.get(instance.name()).and_then(|held| held.postgres.as_deref());
    let requested = instance.postgres_installation().and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    requested.map_err(crate::services::postgres::invalid(instance.name()))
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
    placement.resources.instances.iter().map(|instance| (instance, instance.placed.engine().unwrap_or(ServiceEngine::Postgres)))
}

pub(super) fn concerns(reached: &Selection, is_placed: bool, named: &Environment, subject: &Subject) -> bool {
    let Subject::Declared(address) = subject else { return true };
    let is_reached = |held: &Address| matches!(reached.role(held), Some(Role::Included | Role::Required));
    let is_host = |machine: &Id<{ Kind::Machine }>| !is_placed || is_reached(&machine.into());
    let is_covered = || above(address).any(|above| is_reached(&above));
    let is_member = |network: &Vpc| address.segments().first() == Some(&Segment::Network(network.id.name().clone())) && network.subnets.iter().flat_map(|subnet| &subnet.machines).any(is_host);
    match address.segments() {
        [Segment::Environment(_), ..] => true,
        [Segment::Machine(_), ..] => !is_placed || is_covered(),
        [Segment::Network(_), ..] => named.networks.iter().any(is_member),
        [Segment::Zone(_), ..] => named.routes.iter().any(|route| matches!(&route.target, Target::Declared(target) if is_reached(target))),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_), ..] =>
            named.assets().any(|asset| asset.address().contains(address) && asset.attachment().or(asset.machine()).is_some_and(is_host)),
        _ => is_covered(),
    }
}
