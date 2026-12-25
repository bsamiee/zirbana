use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use zirbana::app::process::Trigger;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::app::{App, Setting};
use zirbana::container::Lifetime;
use zirbana::daemon::{BACKUP, Binary, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Target;
use zirbana::telemetry::Telemetry;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};
use zirbana_postgres::installation::Installation;
use zirbana_registry::platforms;

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::changes::{self, above, joined};
use crate::containers::pinned;
use crate::host::digest;
use crate::inventory::Inventory;
use crate::network::Topology;
use crate::plan::{Artifacts, Planner, platform};
use crate::record::Replica;
use crate::release::Running;
use crate::state::{Snapshot, sealed};
use crate::worker::Duty;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    Planner { operator, named, .. }: &Planner<'_>,
    placement: &Placement,
    inventory: &Inventory,
    Artifacts { builds, images, schemas }: &Artifacts<'_>,
    state: &Snapshot,
    key: &SecretString,
) -> Result<BTreeMap<Address, Value>, DeploymentError> {
    let host = operator.host;
    let image = |reference: &Reference| images.get(reference).map(|image| image.reference.clone());
    let platform = |machine: &Name| platform(inventory, machine).map(|platform| platforms::display(&platform).to_string());
    let resources = &placement.resources;
    let apps = operator.document.apps.iter().map(|app| {
        let name = app.id.name();
        let source = match (&app.source, builds.restored.get(name), builds.planned.get(name).and_then(Option::as_ref)) {
            (Source::Image(source), ..) => json!({ "image": image(&source.reference.reference) }),
            (_, Some((_, restored)), _) => json!({ "image": restored.values().next().map(|held| held.digest.to_string()) }),
            (_, None, Some(planned)) => json!({ "source": planned.capture.to_string() }),
            (_, None, None) => json!({ "checkout": builds.sources.as_ref().map(|sources| sources.tree().to_string()) }),
        };
        let overrides = named.overrides.iter().find(|stated| stated.app == app.id);
        let telemetry = crate::observation::settings(operator.document, Some(named));
        let secrets = held(app, telemetry, &operator.held.names);
        let settings = sealed(key, &json!({ "stated": app.settings, "secrets": secrets, "overrides": overrides, "telemetry": telemetry }))?;
        let runs = placement.processes.iter().filter(|run| run.process.app == app.id && !matches!(run.trigger, Trigger::Seed(_)));
        let configured = joined(source.clone(), json!({ "settings": settings }));
        Ok(runs.map(|run| (Address::from(&run.process), configured.clone())).chain([(Address::from(&app.id).child(Segment::Artifacts), source)]).collect::<Vec<_>>())
    });
    let services = resources.instances.iter().filter_map(|instance| {
        let service = service_image(instance, state)?;
        let settings = (instance.placed.engine() == Some(ServiceEngine::Postgres)).then_some(&named.postgres);
        Some((instance.address().child(Segment::Runtime), json!({ "image": pinned(&service).reference, "major": instance.placed.major, "settings": settings })))
    });
    let containers = resources.containers.iter().map(|container| Ok((Address::from(&container.id), json!({ "image": image(container.image.as_ref()), "environment": sealed(key, &container.env)? }))));
    let daemons = resources.daemons.iter().map(async |daemon| {
        let program = match &daemon.binary {
            Binary::Present => None,
            Binary::File(file) => Some(hex::encode(digest(host.root.join(file)).await.map_err(|error| DeploymentError::from(error).at(&daemon.id))?)),
        };
        Ok((Address::from(&daemon.id), json!({ "digest": program, "platform": platform(daemon.on.name()), "environment": sealed(key, &daemon.env)? })))
    });
    let scheduled = named.backup.as_ref().and_then(|backups| Some((backups.store.name(), backups.schedule?)));
    let duties = named.machines.iter().map(|machine| machine.id.name()).flat_map(|machine| {
        let here = resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        let messaging = here.clone().flat_map(|instance| &instance.shares).filter(|share| share.kind.messages().next().is_some()).map(|share| &share.owner).collect::<Vec<_>>();
        let archived = crate::continuity::databases(here).map(|(_, share)| &share.owner).collect::<Vec<_>>();
        let relayed = (!messaging.is_empty()).then(|| (OUTBOX_RELAY, json!(messaging)));
        let archiving = scheduled.filter(|_| !archived.is_empty());
        let archiving = archiving.map(|(store, schedule)| (BACKUP, json!({ "databases": archived, "every": schedule.every, "within": schedule.limit(), "keep": schedule.keep, "store": store })));
        [relayed, archiving].into_iter().flatten().map(|(duty, stated)| (machine, duty, stated)).collect::<Vec<_>>()
    });
    let duties = duties.collect::<Vec<_>>();
    let engine = OptionFuture::from((!duties.is_empty()).then(|| host.engine.digest()));
    let schemas = schemas.digests().map(|schema| (schema.owner, json!({ "schema": schema.digest })));
    let apps = apps.collect::<Result<Vec<_>, serde_json::Error>>()?.into_iter().flatten();
    let containers = containers.collect::<Result<Vec<_>, serde_json::Error>>()?;
    let (daemons, engine) = tokio::join!(join_all(daemons), engine);
    let daemons = daemons.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    let engine = engine.transpose()?.map(hex::encode);
    let duties = duties.into_iter().filter_map(|(machine, duty, stated)| {
        let work = json!({ "command": Duty::command(), "digest": engine, "platform": platform(machine), "scope": "system", "for": stated });
        Some((changes::machine(machine, Some(Segment::Daemon(duty.parse().ok()?))), work))
    });
    Ok(apps.chain(services).chain(schemas).chain(containers).chain(daemons).chain(duties).collect())
}

fn held<'held>(app: &App, telemetry: Option<&Telemetry>, secrets: &'held BTreeMap<String, SecretString>) -> BTreeMap<String, Option<&'held str>> {
    let named = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| app_variable(&app.id, key));
    let named = named.chain(telemetry.into_iter().flat_map(|stated| stated.headers.values().cloned()));
    named.map(|name| (name.to_string(), secrets.get(name.as_ref()).map(ExposeSecret::expose_secret))).collect()
}

pub(crate) fn service_image(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Option<ImageDigest> {
    let installed = installed(instance, state).ok().flatten().map(|installation| zirbana_placement::postgres::image(&installation));
    installed.or_else(|| Some(instance.placed.engine()?.image().clone()))
}

fn installed(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.services.instances.get(instance.name()).and_then(|held| held.postgres.as_deref());
    let requested = instance.postgres_installation().and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    requested.map_err(crate::services::postgres::invalid(instance.name()))
}

pub(crate) fn unusable(placement: &Placement, state: &Snapshot, topology: &Topology<'_>) -> Vec<DeploymentError> {
    let (instances, placed) = (&placement.resources.instances, placed(placement));
    let release = |owner: &Address| match owner.segments() {
        [app @ Segment::App(_), Segment::Process(_)] => Some(Address::from(app.clone()).child(Segment::Release)),
        _ => None,
    };
    let runs = |replica: &Replica| match release(&replica.owner) {
        Some(release) => {
            let released = state.record(&release).and_then(|record| Running::read(record.requests().next()?).ok().flatten());
            released.is_some_and(|running| running.containers.contains_key(replica))
        }
        None => state.record(&replica.owner).is_some_and(|record| !record.is_vacant()) || state.services.server(&replica.owner).is_some(),
    };
    let moved = state.volumes.stranded(&placed, runs).map(|(owner, reason)| (release(owner).unwrap_or_else(|| owner.clone()), DeploymentError::Reported(reason)));
    let (_, misplaced) = state.services.clone().place(owned(placement));
    let invalid = instances.iter().filter_map(|instance| Some((instance.address(), installed(instance, state).err()?)));
    let refused = moved.chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).chain(invalid).chain(topology.unattachable());
    refused.map(|(owner, error): (Address, DeploymentError)| error.at(owner)).collect()
}

pub(crate) fn placed(placement: &Placement) -> BTreeSet<Replica> {
    let replica = |owner: Address, on: &Name, number: Option<NonZero<usize>>| Replica { owner, machine: Some(on.clone()), number };
    let serving = placement.processes.iter().filter(|run| !run.trigger.is_task());
    let copies = serving.flat_map(|run| run.on.iter().flat_map(move |(on, copies)| (1..=copies.get()).map(move |number| replica((&run.process).into(), on.name(), NonZero::new(number)))));
    let servers = placement.resources.instances.iter().filter_map(|instance| Some(replica(instance.address(), instance.placed.machine()?.name(), None)));
    let lasting = placement.resources.containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable));
    copies.chain(servers).chain(lasting.map(|container| replica((&container.id).into(), container.on.name(), None))).collect()
}

pub(crate) fn owned(placement: &Placement) -> impl Iterator<Item = (&Instance<InstancePlacement>, ServiceEngine)> {
    placement.resources.instances.iter().map(|instance| (instance, instance.placed.engine().unwrap_or(ServiceEngine::Postgres)))
}

pub(crate) fn concerns(reached: &Selection, is_placed: bool, named: &Environment, subject: &Subject) -> bool {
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
