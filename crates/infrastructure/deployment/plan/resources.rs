use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::task::spawn_blocking;
use zirbana::app::process::Trigger;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::container::Lifetime;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, BACKUP_SANITIZED, Binary, COLLECTOR, LIVENESS, MONITOR, OUTBOX_RELAY};
use zirbana::names::VariableName;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{environment::Environment, errors::Subject, names::Name, network::Vpc};
use zirbana::{
    route::{Addressed, Visibility},
    telemetry::AlertReceiver,
};
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};
use zirbana_placement::{catalog::ServiceEngine, placement::Placement};
use zirbana_postgres::installation::Installation;
use zirbana_registry::platforms;

use crate::accounts::credentials::Secret;
use crate::changes::{self, ancestors, overlay};
use crate::containers::{pinned, volumes};
use crate::continuity::data;
use crate::continuity::sanitized::{self, Original};
use crate::definition::values::Values;
use crate::host::duty::Duty;
use crate::network::Topology;
use crate::network::ingress::liveness;
use crate::plan::inventory::Inventory;
use crate::plan::{Artifacts, Planner, platform};
use crate::state::record::Replica;
use crate::state::release::Running;
use crate::state::{Snapshot, sealed};
use crate::{DeploymentError, RecordError};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn credential_work(credentials: &BTreeSet<crate::rotation::Generation>) -> Value { credentials.first().map_or_default(|_| json!({ "credentials": credentials })) }

pub(super) async fn specifications(
    planner: &Planner<'_>,
    placement: &Placement,
    inventory: &Inventory,
    Artifacts { builds, images, schemas, .. }: &Artifacts<'_>,
    state: &Snapshot,
    key: &SecretString,
) -> Result<BTreeMap<Address, Value>, DeploymentError> {
    let Planner { operator, named, .. } = planner;
    let host = operator.host;
    let image = |reference: &Reference| images.get(reference).map(|image| image.reference.whole());
    let platform = |machine: &Name| platform(inventory, machine).map(|platform| platforms::display(&platform).to_string());
    let resources = &placement.resources;
    let values = Values { document: operator.document, environment: Some(named), secrets: &operator.held.names };
    let telemetry = crate::observation::settings(operator.document, Some(named));
    let endpoint = named.collection.as_ref().and_then(|collection| collection.store.as_ref()).map(|store| &store.endpoint);
    let observation = crate::observation::collection::configured(named);
    let journal = operator.project.journal.as_ref().map_or_default(|_| json!({ "journal": true }));
    let apps = operator.document.apps.iter().map(|app| {
        let name = app.id.name();
        let source = match (&app.source, builds.restored.get(name), builds.planned.get(name).and_then(Option::as_ref)) {
            (Source::Image(source), ..) => json!({ "image": image(&source.reference.reference) }),
            (_, Some((_, restored)), _) => json!({ "image": restored.values().next().map(|held| held.digest.to_string()) }),
            (_, None, Some(input)) => json!({ "source": input.capture.to_string() }),
            (_, None, None) => json!({ "checkout": builds.sources.as_ref().map(|sources| sources.tree().to_string()) }),
        };
        let overrides = named.overrides.iter().find(|stated| stated.app == app.id);
        let exports = !matches!(app.source, Source::Files(_));
        let app_telemetry = telemetry.filter(|_| exports && endpoint.is_none());
        let receiver = endpoint.filter(|_| exports).map_or_default(|address| json!({ "receiver": address }));
        let headers = app_telemetry
            .into_iter()
            .flat_map(|stated| stated.headers.values())
            .map(|variable| (variable, operator.held.names.get(variable.as_ref()).map(ExposeSecret::expose_secret)))
            .collect::<BTreeMap<_, _>>();
        let settings = json!({ "stated": app.settings, "secrets": headers, "overrides": overrides, "telemetry": app_telemetry });
        let settings = overlay(overlay(settings, journal.clone()), receiver);
        let credentials = crate::rotation::generations(values, app, &resources.instances, state);
        let imports = planner.grants.generations(&(&app.id).into());
        let settings = if credentials.is_empty() && imports.is_empty() { sealed(key, &settings) } else { sealed(key, &(settings, credentials, imports)) }?;
        let runs = placement.processes.iter().filter(move |run| run.process.app == app.id && !matches!(run.trigger, Trigger::Seed(_)));
        let configured = overlay(source.clone(), json!({ "settings": settings }));
        let runs = runs
            .map(move |run| {
                let address = Address::from(&run.process);
                let workload = overlay(configured.clone(), json!({ "routes": liveness::targets(placement.routes_to(&address), liveness::path(&run.keep, run.port)) }));
                let program = app.process(&run.process.process).map(|process| values.process(app, (&run.process.process, process)).specification(key)).transpose()?;
                Ok((address, overlay(workload, program.unwrap_or_default())))
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        Ok(runs.into_iter().chain([(Address::from(&app.id).child(Segment::Artifacts), source)]))
    });
    let services = resources.instances.iter().filter_map(|instance| {
        let service = service_image(instance, state)?;
        let settings = match instance.placed.engine() {
            Some(ServiceEngine::Postgres) => instance.startup(&named.postgres),
            _ => instance.settings.clone(),
        };
        Some((instance.address().child(Segment::Runtime), overlay(json!({ "image": pinned(&service).reference.whole(), "major": instance.placed.major, "settings": settings }), journal.clone())))
    });
    let containers = resources.containers.iter().map(|container| {
        let address = Address::from(&container.id);
        let work = json!({ "image": image(container.image.as_ref()), "routes": liveness::targets(placement.routes_to(&address), liveness::path(&container.keep, container.port)) });
        let program = values.container(container);
        let env = program.specification(key)?;
        let generation = crate::rotation::workload_generations(values.view(), &program, &resources.instances, state);
        Ok((address, overlay(overlay(work, journal.clone()), overlay(env, credential_work(&generation)))))
    });
    let daemons = resources.daemons.iter().filter(|daemon| planner.includes(placement, &(&daemon.id).into()));
    let daemons = daemons.map(async |daemon| {
        let uploaded = match &daemon.binary {
            Binary::Present => None,
            Binary::File(file) => Some(hex::encode(digest(host.root.join(file)).await.map_err(|error| DeploymentError::from(error).at(&daemon.id))?)),
        };
        let work = json!({ "digest": uploaded, "platform": platform(daemon.on.name()) });
        let program = values.daemon(daemon);
        let generation = crate::rotation::workload_generations(values.view(), &program, &resources.instances, state);
        Ok((Address::from(&daemon.id), overlay(work, overlay(program.specification(key)?, credential_work(&generation)))))
    });
    let scheduled = named.backup.as_ref().filter(|backup| backup.schedule.or(backup.sanitized).is_some());
    let login = |credential: Secret| sealed(key, &credential.supplied(&operator.accounts.credentials));
    let destination = scheduled.map(|backup| sealed(key, &backup.store)).transpose()?;
    let writer = scheduled.map(|backup| login(Secret::from(&backup.store))).transpose()?;
    let deletion = scheduled.and_then(|backup| Some(Secret::for_store(&backup.store, Some(&backup.deletion.as_ref().filter(|policy| policy.on.is_some())?.credential)))).map(login).transpose()?;
    let expiring = deletion.as_ref().map(|_| crate::continuity::pruning::kept(operator.document, &resources.instances, named, state, &BTreeSet::new()));
    let originals = sanitized::originals(host, operator.document, named, &resources.instances).await?;
    let originals = originals.into_iter().map(|(owner, original)| Ok((owner, sealed(key, &original)?, original))).collect::<Result<Vec<_>, serde_json::Error>>()?;
    let input = |name: &VariableName| (name.to_string(), operator.held.names.get(name.as_ref()).map(ExposeSecret::expose_secret));
    let headers = telemetry.map(|stated| sealed(key, &stated.headers.values().map(input).collect::<BTreeMap<_, _>>())).transpose()?;
    let receivers = named.alert_receivers().flat_map(AlertReceiver::variables).map(input).collect::<BTreeMap<_, _>>();
    let gateway = crate::network::ingress::owner(placement, state)?;
    let monitoring = crate::observation::monitoring::enabled(named)
        .then(|| {
            let policy = (&named.monitoring, &named.alerts, &named.objectives, named.alert_receivers().collect::<Vec<_>>(), receivers);
            sealed(key, &(policy, &gateway, &placement.routes, &named.ingress, &observation))
        })
        .transpose()?;
    let restoring = crate::continuity::lost_machine::awaiting(state)?;
    let readers = placement.dependencies.readers().filter_map(|(owner, reader)| restoring.contains(owner).then_some(reader)).collect::<BTreeSet<_>>();
    let available = |owner: &Address| !restoring.contains(owner) && !readers.contains(owner);
    let duties = named.machines.iter().flat_map(|machine| {
        let liveness = liveness::required(placement, &machine.id).then(|| (LIVENESS, json!(operator.project.name)));
        let volumes = crate::continuity::schedule::volumes(placement, &machine.id);
        let pruning = scheduled.filter(|backup| backup.deletion.as_ref().and_then(|policy| policy.on.as_ref()) == Some(&machine.id)).map(|backup| {
            (
                BACKUP_PRUNE,
                json!({
                    "store": backup.store.name(), "destination": destination, "schedule": backup.schedule, "sanitized": backup.sanitized,
                    "deletion": backup.deletion, "credentials": deletion, "kept": expiring,
                }),
            )
        });
        let monitoring = monitoring.filter(|_| crate::observation::monitoring::needed(named, &machine.id, gateway.as_ref())).map(|held| (MONITOR, json!({ "settings": held })));
        let collecting = observation.as_ref().map(|collection| {
            let hosted = collection.store.as_ref().is_none_or(|store| store.on == machine.id);
            (COLLECTOR, json!({ "collection": collection, "telemetry": telemetry.filter(|_| hosted), "credentials": headers.filter(|_| hosted), "prometheus": named.prometheus }))
        });
        let machine = machine.id.name();
        let here = resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        let ready = here.clone().flat_map(|instance| &instance.shares).filter(|share| available(&share.owner));
        let messaging = ready.filter(|share| share.kind.messages().next().is_some()).map(|share| &share.owner).collect::<Vec<_>>();
        let sources = data::declared(here.clone(), volumes).filter(|source| available(&source.owner) && source.data.covered(state));
        let archived = sources.map(|source| state.archive_owners.get(&source.owner).cloned().unwrap_or(source.owner)).collect::<Vec<_>>();
        let relayed = (!messaging.is_empty()).then(|| (OUTBOX_RELAY, json!(messaging)));
        let archiving = scheduled.filter(|_| !archived.is_empty()).and_then(|backup| Some((backup, backup.schedule?)));
        let archiving = archiving.map(|(backup, schedule)| {
            (
                BACKUP,
                json!({
                    "resources": archived, "every": schedule.every, "within": schedule.limit(), "lock": backup.lock,
                    "store": backup.store.name(), "destination": destination, "credentials": writer,
                }),
            )
        });
        let is_here = |original: &Original| here.clone().any(|instance| original.data.instance() == Some(instance.name()));
        let changed = originals.iter().filter(|(owner, _, original)| available(owner) && original.data.covered(state) && is_here(original));
        let changed = changed.map(|(owner, changes, _)| (owner, changes)).collect::<BTreeMap<_, _>>();
        let sanitizing = scheduled.filter(|_| !changed.is_empty()).and_then(|backup| Some((backup, backup.sanitized?)));
        let sanitizing = sanitizing.map(|(backup, schedule)| {
            (
                BACKUP_SANITIZED,
                json!({
                    "resources": changed.keys().collect::<Vec<_>>(), "changes": changed.values().collect::<Vec<_>>(), "every": schedule.every, "within": schedule.limit(),
                    "store": backup.store.name(), "destination": destination, "credentials": writer,
                }),
            )
        });
        [relayed, archiving, sanitizing, pruning, liveness, collecting, monitoring].into_iter().flatten().map(move |(duty, stated)| (machine, duty, stated))
    });
    let duties = duties.collect::<Vec<_>>();
    let engine = OptionFuture::from((!duties.is_empty()).then(|| host.engine.release_identity()));
    let schemas = schemas.digests().map(|schema| (schema.owner, json!({ "schema": schema.digest })));
    let apps = apps.collect::<Result<Vec<_>, serde_json::Error>>()?.into_iter().flatten();
    let containers = containers.collect::<Result<Vec<_>, serde_json::Error>>()?;
    let (daemons, engine) = tokio::join!(join_all(daemons), engine);
    let daemons = daemons.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    let engine = engine.transpose()?;
    let duties = duties.into_iter().filter_map(|(machine, duty, stated)| {
        let work = json!({ "command": Duty::command(), "release": engine, "platform": platform(machine), "scope": "system", "for": stated });
        Some((changes::machine_address(machine, Some(Segment::Daemon(duty.parse().ok()?))), work))
    });
    Ok(apps.chain(services).chain(schemas).chain(containers).chain(daemons).chain(duties).collect())
}

pub(crate) fn service_image(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Option<ImageDigest> {
    let installed = postgres_installation(instance, state).ok().flatten().map(|installation| zirbana_placement::postgres::image(&installation));
    installed.or_else(|| Some(instance.placed.engine()?.image().clone()))
}

fn postgres_installation(instance: &Instance<InstancePlacement>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.services.instances.get(instance.name()).and_then(|held| held.postgres.as_deref());
    let requested = instance.postgres_installation().and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    requested.map_err(crate::services::postgres::invalid(instance.name()))
}

pub(crate) fn placement_conflicts(placement: &Placement, state: &Snapshot, topology: &Topology<'_>) -> Vec<DeploymentError> {
    let replicas = replicas(placement);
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
    let stranded = state.volumes.stranded(&replicas, runs).filter(|(owner, _)| owner.kind() != Kind::Volume);
    let moved = stranded.map(|(owner, reason)| (release(owner).unwrap_or_else(|| owner.clone()), RecordError::Retained(nev![reason]).into()));
    let (_, misplaced) = state.services.clone().place(service_engines(placement));
    let invalid = placement.resources.instances.iter().filter_map(|instance| Some((instance.address(), postgres_installation(instance, state).err()?)));
    let relocated = placement.resources.volumes.iter().filter_map(|volume| Some((Address::from(&volume.id), volumes::require_in_place(&state.volumes, volume, Some(volume.on.name())).err()?)));
    let storage = placement.resources.instances.iter().filter_map(|instance| {
        let reason = state.services.storage_conflict(&state.volumes, instance)?;
        Some((instance.address().child(Segment::Runtime), DeploymentError::Reported(reason)))
    });
    let refused = moved.chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).chain(invalid).chain(relocated).chain(storage).chain(topology.unattachable());
    refused.map(|(owner, error): (Address, DeploymentError)| error.at(owner)).collect()
}

pub(crate) fn replicas(placement: &Placement) -> BTreeSet<Replica> {
    let replica = |owner: Address, on: &Name, number: Option<NonZero<usize>>| Replica { owner, machine: Some(on.clone()), number };
    let serving = placement.processes.iter().filter(|run| !run.trigger.is_task());
    let copies = serving.flat_map(|run| run.on.iter().flat_map(move |(on, copies)| (1..=copies.get()).map(move |number| replica((&run.process).into(), on.name(), NonZero::new(number)))));
    let servers = placement.resources.instances.iter().filter_map(|instance| Some(replica(instance.address(), instance.placed.machine()?.name(), None)));
    let lasting = placement.resources.containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable));
    let volumes = placement.resources.volumes.iter().map(|volume| replica((&volume.id).into(), volume.on.name(), None));
    copies.chain(servers).chain(lasting.map(|container| replica((&container.id).into(), container.on.name(), None))).chain(volumes).collect()
}

pub(crate) fn service_engines(placement: &Placement) -> impl Iterator<Item = (&Instance<InstancePlacement>, ServiceEngine)> {
    placement.resources.instances.iter().map(|instance| (instance, instance.placed.engine().unwrap_or(ServiceEngine::Postgres)))
}

pub(crate) fn includes_subject(reached: &Selection, is_placed: bool, (named, routes): (&Environment, &[Addressed]), subject: &Subject) -> bool {
    let Subject::Declared(address) = subject else { return true };
    let is_reached = |held: &Address| matches!(reached.role(held), Some(Role::Included | Role::Required));
    let is_host = |machine: &Id<{ Kind::Machine }>| !is_placed || is_reached(&machine.into());
    let is_covered = || ancestors(address).any(|above| is_reached(&above));
    let is_member = |network: &Vpc| address.segments().first() == Some(&Segment::Network(network.id.name().clone())) && network.subnets.iter().flat_map(|subnet| &subnet.machines).any(is_host);
    match address.segments() {
        [Segment::Environment(_), ..] => true,
        [Segment::Machine(_), ..] => !is_placed || is_covered(),
        [Segment::Network(_), ..] => named.networks.iter().any(is_member),
        [Segment::Zone(domain), rest @ ..] => routes.iter().any(|route| {
            route.address.zone.id().domain() == domain
                && route.route.visibility == Visibility::Public
                && (rest.is_empty() || route.route.edge.is_some())
                && route.route.target.declared().is_some_and(|target| reached.role(target) == Some(Role::Included))
        }),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_), ..] =>
            named.assets().any(|asset| asset.address().contains(address) && asset.attachment().or(asset.machine()).is_some_and(is_host)),
        _ => is_covered(),
    }
}

async fn digest(file: PathBuf) -> io::Result<[u8; 32]> { spawn_blocking(move || zirbana_filesystem::digest(fs_err::File::open(file)?)).await? }
