use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Trigger};
use zirbana::app::source::{ImageDigest, Source};
use zirbana::backups::Backups;
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::{self, Daemon, Supervision};
use zirbana::hosting::ServiceKind;
use zirbana::machine::Machine;
use zirbana::names::VariableName;
use zirbana::overrides::Override;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::{
    environment::Environment,
    errors::Subject,
    names::Name,
    network::{Subnet, Vpc},
};
use zirbana::{route::Addressed, telemetry::AlertReceiver};
use zirbana_placement::resources::Run;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_placement::{catalog::ServiceEngine, placement::Placement};
use zirbana_postgres::installation::Installation;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_state::records::Fingerprint;

use crate::accounts::credentials::Secret;
use crate::application::artifacts::Artifact;
use crate::application::generated_files::source_tree;
use crate::changes::machine_address;
use crate::containers::volumes;
use crate::continuity::sanitized;
use crate::continuity::{data, lost_machine, pruning, schedule};
use crate::definition::values::Values;
use crate::machines::supervisor;
use crate::network::Topology;
use crate::network::connectivity::private_routes::resolving;
use crate::observation::{collection, monitoring};
use crate::operator::Operator;
use crate::plan::inventory::Inventory;
use crate::plan::{Artifacts, Planner, platform};
use crate::state::release::Replica;
use crate::state::work::databases::{Database, Message, ShareSettings};
use crate::state::work::duties::{
    ArchiveSchedule, ArchiveStore, ArchivedAddress, Assignment, BaseBackupSchedule, CollectionSettings, Duty, MonitorSettings, RetentionPolicy, SanitizationSchedule, ServerRetention, StoreRetention,
};
use crate::state::work::servers::Server;
use crate::state::work::workloads::{Process, Program};
use crate::state::work::{self, Work};
use crate::state::{Snapshot, sealed};
use crate::{DeploymentError, FailureClass, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Settled<'plan> {
    planner: &'plan Planner<'plan>,
    placement: &'plan Placement,
    inventory: &'plan Inventory,
    artifacts: &'plan Artifacts<'plan>,
    state: &'plan Snapshot,
    values: Values<'plan>,
    key: &'plan SecretString,
}

impl<'plan> Settled<'plan> {
    fn sealed(&self, value: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { sealed(self.key, value) }

    fn supplied(&self, name: &VariableName) -> (String, Option<&'plan str>) { (name.to_string(), self.planner.operator.held.names.get(name.as_ref()).map(ExposeSecret::expose_secret)) }

    fn image(&self, reference: &Reference) -> Option<ImageDigest> { self.artifacts.images.get(reference).map(digest_of) }

    fn platform(&self, machine: &Name) -> Option<String> { platform(self.inventory, machine).map(|platform| platforms::display(&platform).to_string()) }

    const fn journal(&self) -> bool { self.planner.operator.project.journal.is_some() }

    // --- [APPLICATIONS]

    fn source(&self, app: &App) -> work::workloads::Artifacts {
        use work::workloads::Artifacts::{Captured, Checkout, Image};

        let (builds, name) = (&self.artifacts.builds, app.id.name());
        match (&app.source, builds.artifacts.get(name).and_then(Artifact::inputs)) {
            (Source::Image(source), _) => Image(self.image(&source.reference.reference)),
            (_, Some(inputs)) => Captured(inputs),
            (_, None) => Checkout(builds.sources.as_ref().map(|sources| sources.tree().to_string())),
        }
    }

    fn settings(&self, app: &App) -> Result<Fingerprint, serde_json::Error> {
        let Planner { operator, named, grants, .. } = self.planner;
        let is_exporting = !matches!(app.source, Source::Files(_));
        let stores = collection::stores(named).filter(|_| is_exporting).map(|store| (&store.on, &store.endpoint)).collect::<Vec<_>>();
        let telemetry = crate::observation::settings(operator.document, Some(named)).filter(|_| is_exporting && stores.is_empty());
        let headers = telemetry.into_iter().flat_map(|telemetry| telemetry.headers.values()).map(|name| self.supplied(name)).collect::<BTreeMap<_, _>>();
        let overrides = named.overrides.iter().find(|declared| declared.app == app.id).and_then(Override::without_rollout);
        let credentials = self.state.app_generations(self.values, app, &self.placement.resources.instances);
        let programs = self.placement.processes.iter().filter(|run| run.process.app == app.id).map(|run| Address::from(&run.process));
        let entrances = programs.flat_map(|program| resolving(named, self.placement, self.state, &program)).collect::<BTreeSet<_>>();
        self.sealed(&(&app.settings, headers, overrides, telemetry, stores, self.journal(), credentials, grants.receipts(&(&app.id).into()), entrances))
    }

    async fn interfaces(&self) -> BTreeMap<Address, String> {
        let Operator { document, host, .. } = &self.planner.operator;
        let placed = document.apps.iter().filter(|app| self.placement.processes.iter().any(|run| run.process.app == app.id));
        let read = source_tree(host, self.planner.bound).interfaces(placed).await.into_iter().filter_map(|(process, interface)| {
            let address = Address::from(&process);
            let recorded = if let Some(Work::Process(Process { api, .. })) = self.state.work(&address) { api.clone() } else { None };
            let digest = interface.map_or_else(
                |error| {
                    tracing::warn!(process = %address, error = %Report::new(error), "could not read what the process answers");
                    recorded
                },
                |interface| Some(interface.digest),
            );
            Some((address, digest?))
        });
        read.collect()
    }

    fn applications(&self, interfaces: &BTreeMap<Address, String>) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let apps = self.planner.operator.document.apps.iter().map(|app| {
            let (artifacts, settings) = (self.source(app), self.settings(app)?);
            let runs = self.placement.processes.iter().filter(|run| run.process.app == app.id && !matches!(run.trigger, Trigger::Seed(_)));
            let processes = runs.map(|run| {
                let address = Address::from(&run.process);
                let program = app.process(&run.process.process).map(|process| self.values.process(app, (&run.process.process, process)).specification(self.key)).transpose()?;
                let on = run.on.targets().collect();
                let routed = self.placement.is_routed(&address);
                let api = interfaces.get(&address).cloned();
                let process = Process { artifacts: Some(artifacts.clone()), api, routed, settings: Some(settings), ..process(app, run, on, program.unwrap_or_default())? };
                Ok((address, Work::Process(process)))
            });
            let artifact = match self.artifacts.builds.artifacts.get(app.id.name()) {
                Some(Artifact::Copy { from, inputs }) => work::workloads::Artifacts::Copy { from: digest_of(from), inputs: inputs.clone() },
                _ => artifacts.clone(),
            };
            let source = (Address::from(&app.id).child(Segment::Artifacts), Work::Artifacts(artifact));
            Ok(processes.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().chain([source]).collect::<Vec<_>>())
        });
        Ok(apps.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().flatten().collect())
    }

    // --- [SERVICES]

    fn servers(&self) -> impl Iterator<Item = (Address, Work)> {
        let instances = self.placement.resources.instances.iter().filter(|instance| matches!(instance.hosting, Hosting::Machines { .. }));
        instances.filter_map(|instance| {
            let settings = match instance.hosting.engine() {
                Some(ServiceEngine::Postgres) => instance.startup(&self.planner.named.postgres),
                _ => instance.settings.clone(),
            };
            let fronting = instance.hosting.machines().filter(|_| instance.category == ServiceKind::ReverseProxy);
            let fronts = fronting.flat_map(|on| self.placement.fronted(on)).cloned().collect();
            let on = instance.hosting.machines().cloned().collect();
            let server = Server { major: instance.hosting.major(), settings, journal: self.journal(), fronts, ..server(instance, on, service_image(instance, self.state)?) };
            Some((instance.address().child(Segment::Runtime), Work::Server(server)))
        })
    }

    fn containers(&self) -> Result<Vec<(Address, Work)>, serde_json::Error> {
        let containers = self.placement.resources.containers.iter().map(|declared| {
            let (address, program) = (Address::from(&declared.id), self.values.container(declared));
            let credentials = self.state.program_generations(self.values.view(), &program, &self.placement.resources.instances);
            let container = work::workloads::Container {
                on: Some(declared.on.clone().into()),
                image: self.image(declared.image.as_ref()),
                journal: self.journal(),
                routed: self.placement.is_routed(&address),
                credentials,
                imports: self.planner.grants.receipts(&address),
                entrances: resolving(self.planner.named, self.placement, self.state, &address),
                ..container(declared, program.specification(self.key)?)
            };
            Ok((address, Work::Container(container)))
        });
        containers.collect()
    }

    // --- [DAEMONS]

    async fn daemons(&self) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let daemons = self.placement.resources.daemons.iter().filter(|daemon| self.planner.includes(self.placement, &(&daemon.id).into())).map(async |declared| {
            let program = self.values.daemon(declared);
            let credentials = self.state.program_generations(self.values.view(), &program, &self.placement.resources.instances);
            let uploaded = match &declared.binary {
                daemon::Binary::Present => None,
                daemon::Binary::File(file) => Some(digest(self.planner.operator.host.root.join(file))),
            };
            let sha256 = OptionFuture::from(uploaded).await.transpose().map_err(|error| DeploymentError::from(error).at(&declared.id))?;
            let daemon = daemon(declared, sha256, program.specification(self.key)?);
            let (address, on, platform) = (Address::from(&declared.id), Some(declared.on.clone()), self.platform(declared.on.name()));
            let imports = self.planner.grants.receipts(&address);
            Ok((address, Work::Daemon(work::machines::Daemon { on, platform, credentials, imports, ..daemon })))
        });
        join_all(daemons).await.into_iter().collect()
    }

    async fn duties(&self) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let Planner { operator, named, .. } = self.planner;
        let (instances, state) = (&self.placement.resources.instances, self.state);
        let scheduled = named.backup.as_ref().filter(|backup| backup.schedule.or(backup.sanitized).is_some());
        let continuous = named.backup.as_ref().and_then(|backup| Some((backup, backup.continuous?)));
        let store = |backup: &Backups, credential: Secret| {
            let credentials = self.sealed(&credential.supplied(&operator.accounts.credentials))?;
            Ok::<_, serde_json::Error>(ArchiveStore { name: backup.store.name().to_owned(), settings: self.sealed(&backup.store)?, credentials })
        };
        let writing = scheduled.map(|backup| store(backup, Secret::from(&backup.store))).transpose()?;
        let continuous = continuous.map(|(backup, continuous)| Ok::<_, serde_json::Error>((continuous, store(backup, Secret::from(&backup.store))?))).transpose()?;
        let postgres = || instances.iter().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres));
        let retaining = schedule::retaining(named, state);
        let retained = retaining.iter().flat_map(|(_, stores)| stores).map(|&(policy, deletion)| {
            let is_former = named.backup.as_ref() != Some(policy);
            let servers = || postgres().filter(|_| !is_former).map(Instance::address).collect();
            Ok::<_, serde_json::Error>(RetentionPolicy {
                is_former,
                folders: if is_former { pruning::scheduled(policy) } else { pruning::kept(operator.document, instances, named, state, &BTreeSet::new()) },
                continuous: policy.continuous.map(|policy| ServerRetention { servers: servers(), policy }),
                deletion: deletion.clone(),
                store: store(policy, Secret::for_store(&policy.store, Some(&deletion.credential)))?,
            })
        });
        let retained = StoreRetention { stores: retained.collect::<Result<_, _>>()?, protected: pruning::protected(state) };
        let originals = sanitized::originals(operator.host, operator.document, named, instances).await?.into_iter().map(|(owner, original)| Ok((owner, self.sealed(&original)?, original)));
        let originals = originals.collect::<Result<Vec<_>, serde_json::Error>>()?;
        let telemetry = crate::observation::settings(operator.document, Some(named));
        let headers = telemetry.map(|telemetry| self.sealed(&telemetry.headers.values().map(|name| self.supplied(name)).collect::<BTreeMap<_, _>>())).transpose()?;
        let receivers = named.alert_receivers().flat_map(AlertReceiver::variables).map(|name| self.supplied(name)).collect::<BTreeMap<_, _>>();
        let (entrances, collecting) = (crate::network::ingress::entrances(self.placement, state), collection::configured(named));
        let evaluated = monitoring::enabled(named).then(|| {
            let policy = (&named.monitoring, &named.alerts, &named.objectives, named.alert_receivers().collect::<Vec<_>>(), receivers);
            Ok::<_, DeploymentError>(self.sealed(&(policy, &entrances, monitoring::routes(operator.document, named, self.placement)?, &collecting))?)
        });
        let evaluated = evaluated.transpose()?;
        let restoring = lost_machine::Awaited::of(state).addresses(state);
        let readers = self.placement.dependencies.readers().filter_map(|(owner, reader)| restoring.contains(owner).then_some(reader)).collect::<BTreeSet<_>>();
        let is_available = |owner: &Address| !restoring.contains(owner) && !readers.contains(owner);
        let assigned = named.machines.iter().map(|Machine { id, .. }| {
            let here = instances.iter().filter(|instance| instance.hosting.runs_on(id.name()));
            let written = here.clone().filter(|instance| state.is_written_on(instance, id));
            let is_followed = |database: &Address| here.clone().any(|instance| !state.is_written_on(instance, id) && instance.shares.iter().any(|share| share.owner == *database));
            let messaging = self.placement.relays.iter().filter(|(database, on)| on.contains(id) && is_available(database) && !is_followed(database));
            let messaging = messaging.map(|(database, _)| database.clone()).collect::<BTreeSet<_>>();
            let sources = data::declared(written.clone(), schedule::volumes(self.placement, id)).filter(|source| is_available(&source.owner) && source.data.covered(state));
            let archived = sources.map(|source| ArchivedAddress(state.archive_owners.get(&source.owner).map_or(source.owner, |former| former.0.clone()))).collect::<BTreeSet<_>>();
            let is_here = |original: &sanitized::Original| written.clone().any(|instance| original.data.instance() == Some(instance.name()));
            let copied = originals.iter().filter(|(owner, _, original)| is_available(owner) && original.data.covered(state) && is_here(original));
            let copied = copied.map(|(owner, contents, _)| (owner.clone(), *contents)).collect::<BTreeMap<_, _>>();
            let pruning = retaining.as_ref().filter(|(on, _)| *on == id).map(|_| retained.clone());
            let archiving = scheduled.filter(|_| !archived.is_empty()).and_then(|backup| backup.schedule.zip(writing.clone()).map(|(schedule, store)| (backup.lock, schedule, store)));
            let servers = here.clone().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres)).map(Instance::address).collect::<BTreeSet<_>>();
            let copying = continuous.clone().filter(|_| !servers.is_empty());
            let sanitizing = scheduled.filter(|_| !copied.is_empty()).and_then(|backup| backup.sanitized.zip(writing.clone()));
            let duties = [
                (!messaging.is_empty()).then_some(Assignment::Relay(messaging)),
                archiving.map(|(lock, schedule, store)| Assignment::Archive(ArchiveSchedule { resources: archived, every: schedule.every, within: schedule.limit(), lock, store })),
                copying.map(|(continuous, store)| Assignment::BaseBackup(BaseBackupSchedule { servers, continuous, store })),
                sanitizing.map(|(schedule, store)| Assignment::Sanitize(SanitizationSchedule { resources: copied, every: schedule.every, within: schedule.limit(), store })),
                pruning.map(Assignment::Prune),
                supervisor::Settings::new(&operator.project, self.placement, id).map(|_| Assignment::Supervise(operator.project.name.clone())),
                monitoring::needed(named, id, &entrances).then(|| {
                    let is_forwarding = collection::forwards(named, id);
                    let collecting = collecting.as_ref().map(|collection| CollectionSettings {
                        collection: collection.clone(),
                        telemetry: telemetry.filter(|_| is_forwarding).cloned(),
                        credentials: headers.filter(|_| is_forwarding),
                        prometheus: named.prometheus.clone(),
                    });
                    Assignment::Monitor(Box::new(MonitorSettings { collecting, alerting: evaluated.filter(|_| monitoring::evaluates(named, id, &entrances)) }))
                }),
            ];
            duties.into_iter().flatten().map(|assignment| (id, assignment)).collect::<Vec<_>>()
        });
        let assigned = assigned.flatten().collect::<Vec<_>>();
        let release = OptionFuture::from(assigned.first().map(|_| operator.host.engine.release_identity())).await.transpose()?.unwrap_or_default();
        let duties = assigned.into_iter().map(|(machine, assignment)| {
            let duty = machine_address(machine.name(), Some(assignment.duty().into()));
            (duty, Work::Duty(Duty { release: release.clone(), platform: self.platform(machine.name()), assignment }))
        });
        Ok(duties.collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKS]

pub(super) async fn works(
    planner: &Planner<'_>,
    placement: &Placement,
    inventory: &Inventory,
    artifacts: &Artifacts<'_>,
    state: &Snapshot,
    key: &SecretString,
) -> Result<BTreeMap<Address, Work>, DeploymentError> {
    let values = Values { document: planner.operator.document, environment: Some(planner.named), secrets: &planner.operator.held.names };
    let settled = Settled { planner, placement, inventory, artifacts, state, values, key };
    let (daemons, duties, interfaces) = tokio::join!(settled.daemons(), settled.duties(), settled.interfaces());
    let shares = shares(&placement.resources.instances, artifacts.schemas.digests().map(|schema| (schema.owner, schema.digest)).collect());
    Ok(settled.applications(&interfaces)?.into_iter().chain(settled.servers()).chain(shares).chain(settled.containers()?).chain(daemons?).chain(duties?).collect())
}

pub(crate) fn process<On>(app: &App, run: &Run<On>, on: BTreeMap<ComputeTarget, NonZero<usize>>, program: Program) -> Result<Process, DeploymentError> {
    let Run { port, published, memory, cpus, gpus, mounts, trigger, timeout, keep, .. } = run;
    Ok(Process {
        artifacts: None,
        entry: run.command(&app.source)?,
        run: trigger.clone(),
        inputs: None,
        timeout: *timeout,
        on,
        port: *port,
        api: None,
        published: *published,
        memory: *memory,
        cpus: *cpus,
        gpus: *gpus,
        mounts: mounts.clone(),
        keep: keep.clone(),
        routed: false,
        settings: None,
        program,
    })
}

pub(crate) fn container<On>(declared: &Container<Lifecycle<NonZero<u16>>, On>, program: Program) -> work::workloads::Container {
    let Container { command, memory, cpus, after, mounts, lifetime, run, timeout, keep, keep_running, port, logs, .. } = declared;
    work::workloads::Container {
        on: None,
        image: None,
        command: command.clone(),
        run: *run,
        timeout: *timeout,
        lifetime: *lifetime,
        after: after.clone(),
        port: *port,
        memory: *memory,
        cpus: *cpus,
        mounts: mounts.clone(),
        keep: keep.clone(),
        keep_running: *keep_running,
        logs: *logs,
        journal: false,
        routed: false,
        program,
        credentials: BTreeSet::new(),
        imports: BTreeMap::new(),
        entrances: BTreeSet::new(),
    }
}

pub(crate) fn daemon<On>(declared: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>, sha256: Option<[u8; 32]>, program: Program) -> work::machines::Daemon {
    let Daemon { command, binary, scope, cwd, user, limits, after, logs, keep, schedule, timeout, .. } = declared;
    let Supervision { start, restart, attempts, ready, live, reload, stop } = keep;
    work::machines::Daemon {
        on: None,
        platform: None,
        command: command.clone(),
        binary: match binary {
            daemon::Binary::Present => work::machines::Binary::Installed,
            daemon::Binary::File(file) => work::machines::Binary::Uploaded { file: file.clone(), sha256 },
        },
        scope: *scope,
        cwd: cwd.clone(),
        user: user.clone(),
        limits: *limits,
        after: after.clone(),
        logs: *logs,
        start: *start,
        restart: *restart,
        attempts: *attempts,
        ready: ready.clone(),
        live: live.clone(),
        reload: reload.clone(),
        stop: *stop,
        schedule: schedule.clone(),
        timeout: *timeout,
        program,
        credentials: BTreeSet::new(),
        imports: BTreeMap::new(),
    }
}

pub(crate) fn server<H>(instance: &Instance<H>, on: BTreeSet<Id<{ Kind::Machine }>>, image: ImageDigest) -> Server {
    let Instance { category, memory, cpus, volume, settings, .. } = instance;
    Server { category: *category, on, image, major: None, memory: *memory, cpus: *cpus, volume: volume.clone(), settings: settings.clone(), journal: false, fronts: BTreeSet::new() }
}

pub(crate) fn shares<H>(instances: &[Instance<H>], schemas: BTreeMap<Address, String>) -> impl Iterator<Item = (Address, Work)> {
    instances.iter().flat_map(|instance| &instance.shares).flat_map(move |share| {
        let Share { owner, kind, native_name, origin, replicas } = share;
        let named = |settings| Work::Share(work::databases::Share { name: native_name.clone(), origin: origin.clone(), settings });
        let work = match kind {
            ShareKind::Database { extensions, settings, structure, limits, messages } => Work::Database(Database {
                name: native_name.clone(),
                origin: origin.clone(),
                extensions: extensions.clone(),
                settings: settings.clone(),
                limits: *limits,
                structure: structure.clone(),
                schema: schemas.get(owner).cloned(),
                replicas: *replicas,
                messages: messages.clone(),
            }),
            ShareKind::Bucket(policy) => named(ShareSettings::Bucket(policy.clone())),
            ShareKind::Prefix => named(ShareSettings::Prefix),
            ShareKind::Identity(identity) => named(ShareSettings::Identity(identity.clone())),
        };
        let messages = kind.messages().filter(|message| message.name != *owner && message.delivery.is_stored());
        let messages = messages.map(|message| (message.name.clone(), Work::Message(Message { name: message.native_name.clone(), store: owner.clone(), delivery: message.delivery.clone() })));
        messages.chain([(owner.clone(), work)]).collect::<Vec<_>>()
    })
}

fn digest_of(image: &PinnedImage) -> ImageDigest { ImageDigest { reference: image.reference.clone(), digest: image.digest.clone() } }

// --- [CONFLICTS]

pub(crate) fn service_image(instance: &Instance<Hosting>, state: &Snapshot) -> Option<ImageDigest> {
    let installed = postgres_installation(instance, state).ok().flatten().map(|installation| zirbana_placement::catalog::postgres_image(&installation).clone());
    installed.or_else(|| Some(instance.hosting.engine()?.image().clone()))
}

fn postgres_installation(instance: &Instance<Hosting>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.services.instances.get(instance.name()).and_then(|held| held.cluster()).map(|cluster| &cluster.installation);
    let requested = instance.postgres_installation().and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    requested.map_err(crate::services::postgres::invalid(instance.name()))
}

pub(crate) fn placement_conflicts(placement: &Placement, state: &Snapshot, topology: &Topology<'_>) -> Vec<DeploymentError> {
    let (replicas, copies) = (replicas(placement, Some(state)), state.copies().collect::<BTreeSet<_>>());
    let release = |owner: &Address| match owner.segments() {
        [app @ Segment::App(_), Segment::Process(_)] => Some(Address::from(app.clone()).child(Segment::Release)),
        _ => None,
    };
    let follows = |server: &Address| {
        let replicated = placement.instance(server).filter(|instance| state.is_replicated(instance));
        replicated.is_some_and(|instance| state.writer_of(instance).is_some_and(|writer| instance.hosting.runs_on(writer.name())))
    };
    let runs = |replica: &Replica| match release(&replica.owner) {
        _ if follows(&replica.owner) => false,
        Some(_) => replica.target.as_ref().is_some_and(|on| copies.contains(&(&replica.owner, on, replica.number))),
        None => state.record(&replica.owner).is_some_and(|record| !record.is_vacant()) || state.services.server(&replica.owner).is_some(),
    };
    let moved = state.volumes.stranded(&replicas, runs).map(|(owner, reason)| (release(owner).unwrap_or_else(|| owner.clone()), RecordError::Retained(nev![reason]).into()));
    let (_, misplaced) = state.services.clone().place(service_engines(placement));
    let invalid = placement.resources.instances.iter().filter_map(|instance| Some((instance.address(), postgres_installation(instance, state).err()?)));
    let relocated =
        placement.resources.volumes.iter().filter_map(|volume| Some((Address::from(&volume.id), volumes::require_in_place(&state.volumes, volume, volume.on.first().cloned()).err()?.into())));
    let storage = placement.resources.instances.iter().filter_map(|instance| {
        let reason = state.services.storage_conflict(&state.volumes, instance)?;
        Some((instance.address().child(Segment::Runtime), DeploymentError::reported(FailureClass::Refused, reason)))
    });
    let refused = moved.chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).chain(invalid).chain(relocated).chain(storage).chain(topology.unattachable());
    refused.map(|(owner, error): (Address, DeploymentError)| error.at(owner)).collect()
}

pub(crate) fn replicas(placement: &Placement, state: Option<&Snapshot>) -> BTreeSet<Replica> {
    let replica = |owner: Address, on: &Id<{ Kind::Machine }>, number: Option<NonZero<usize>>| Replica { owner, target: Some(on.clone().into()), number };
    let serving = placement.processes.iter().filter(|run| !run.trigger.is_task());
    let numbers = |process: &Address, on: &Id<{ Kind::Machine }>, copies: NonZero<usize>| {
        let recorded = state.and_then(|state| state.replicas.get(process)).map_or_default(|replicas| replicas.numbers(&on.clone().into()).collect::<Vec<_>>());
        recorded.into_iter().chain((1..).filter_map(NonZero::new)).unique().take(copies.get()).collect::<Vec<_>>()
    };
    let copies = serving.flat_map(|run| {
        let process = Address::from(&run.process);
        run.on.machines().flat_map(|(on, copies)| numbers(&process, on, copies).into_iter().map(|number| replica(process.clone(), on, Some(number))).collect::<Vec<_>>()).collect::<Vec<_>>()
    });
    let servers = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| replica(instance.address(), on, None)));
    let lasting = placement.resources.containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable));
    copies.chain(servers).chain(lasting.map(|container| replica((&container.id).into(), &container.on, None))).collect()
}

pub(crate) fn service_engines(placement: &Placement) -> impl Iterator<Item = (&Instance<Hosting>, ServiceEngine)> {
    placement.resources.instances.iter().map(|instance| (instance, instance.hosting.engine().unwrap_or(ServiceEngine::Postgres)))
}

pub(crate) fn includes_subject(reached: &Selection, is_placed: bool, (named, routes): (&Environment, &[Addressed]), subject: &Subject) -> bool {
    let Subject::Declared(address) = subject else { return true };
    let is_reached = |held: &Address| matches!(reached.role(held), Some(Role::Included | Role::Required));
    let is_host = |machine: &Id<{ Kind::Machine }>| !is_placed || is_reached(&machine.into());
    let is_covered = || address.ancestors().any(|above| is_reached(&above));
    let is_member = |network: &Vpc| address.segments().first() == Some(&Segment::Network(network.id.name().clone())) && network.subnets.iter().flat_map(Subnet::members).any(is_host);
    match address.segments() {
        [Segment::Environment(_), ..] => true,
        [Segment::Machine(_), ..] => !is_placed || is_covered(),
        [Segment::Network(_), ..] => named.networks.iter().any(is_member),
        [Segment::Zone(domain), rest @ ..] => routes.iter().any(|route| {
            route.zone.id().domain() == domain
                && route.is_published()
                && (rest.is_empty() || route.route.edge.is_some())
                && route.route.target.declared().is_some_and(|target| reached.role(target) == Some(Role::Included))
        }),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_), ..] =>
            named.assets().any(|asset| asset.address().contains(address) && asset.attachment().or(asset.machine()).is_some_and(is_host)),
        _ => is_covered(),
    }
}

async fn digest(file: PathBuf) -> io::Result<[u8; 32]> { spawn_blocking(move || zirbana_filesystem::digest(fs_err::File::open(file)?)).await? }
