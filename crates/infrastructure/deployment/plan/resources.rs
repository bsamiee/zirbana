use core::{iter, num::NonZero};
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
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::{self, Daemon, Supervision};
use zirbana::hosting::ServiceKind;
use zirbana::machine::Machine;
use zirbana::names::VariableName;
use zirbana::overrides::Override;
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::{errors::Subject, names::Name, network::Subnet};
use zirbana::{route::Addressed, telemetry::AlertReceiver};
use zirbana_placement::candidates::Located;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::installation::Installation;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_state::records::Fingerprint;

use crate::application::artifacts::{Artifact, ImagePlan};
use crate::application::generated_files::source_tree;
use crate::containers::volumes;
use crate::continuity::lost_machine;
use crate::machines::supervisor;
use crate::network::Topology;
use crate::network::ingress;
use crate::observation::{collection, monitoring};
use crate::plan::inventory::Inventory;
use crate::plan::{Artifacts, Planner, graph};
use crate::state::release::Replica;
use crate::state::work::databases::Message;
use crate::state::work::duties::{Assignment, CollectionSettings, Duty, MonitorSettings};
use crate::state::work::servers::Server;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Process, Program};
use crate::state::work::{self, Work};
use crate::state::{Snapshot, sealed};
use crate::{DeploymentError, FailureClass, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(super) struct Works<'plan> {
    #[deref]
    pub assignment: &'plan graph::Assignment<'plan>,
    pub inventory: &'plan Inventory,
    pub artifacts: &'plan Artifacts<'plan>,
    pub state: &'plan Snapshot,
    pub key: &'plan SecretString,
}

impl Works<'_> {
    pub(super) async fn all(&self) -> Result<BTreeMap<Address, Work>, DeploymentError> {
        let (daemons, duties, interfaces) = tokio::join!(self.daemons(), self.duties(), self.interfaces());
        let shares = shares(&self.placement.resources.instances, self.artifacts.schemas.digests().map(|schema| (schema.owner, schema.digest)).collect());
        Ok(self.applications(&interfaces)?.into_iter().chain(self.servers()).chain(shares).chain(self.containers()?).chain(daemons?).chain(duties?).collect())
    }

    fn sealed(&self, value: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { sealed(self.key, value) }

    fn supplied<'name>(&self, names: impl IntoIterator<Item = &'name VariableName>) -> BTreeMap<String, Option<&str>> {
        names.into_iter().map(|name| (name.to_string(), self.secrets.names.get(name.as_ref()).map(ExposeSecret::expose_secret))).collect()
    }

    fn image(&self, reference: &Reference) -> Option<ImageDigest> { self.artifacts.images.get(reference).map(digest_of) }

    fn platform(&self, machine: &Name) -> Option<String> { self.inventory.platform(machine).map(|platform| platforms::display(&platform).to_string()) }

    fn journal(&self) -> bool { self.project.journal.is_some() }

    fn entrances(&self, program: &Address) -> BTreeSet<Id<{ Kind::Machine }>> { self.resolving_entrances(&self.placement, self.state, program) }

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
        let is_exporting = !matches!(app.source, Source::Files(_));
        let stores = collection::stores(self.environment).filter(|_| is_exporting).map(|store| (&store.on, &store.endpoint)).collect::<Vec<_>>();
        let telemetry = self.telemetry().filter(|_| is_exporting && stores.is_empty());
        let headers = self.supplied(telemetry.into_iter().flat_map(|telemetry| telemetry.headers.values()));
        let overrides = self.environment.overrides.iter().find(|declared| declared.app == app.id).and_then(Override::without_rollout);
        let credentials = self.state.app_generations(self.values(), app, &self.placement.resources.instances);
        let programs = self.placement.processes.iter().filter(|run| run.process.app == app.id).map(Run::address);
        let entrances = programs.flat_map(|program| self.entrances(&program)).collect::<BTreeSet<_>>();
        self.sealed(&(&app.settings, headers, overrides, telemetry, stores, self.journal(), credentials, self.grants.receipts(&(&app.id).into()), entrances))
    }

    async fn interfaces(&self) -> BTreeMap<Address, String> {
        let placed = self.document.apps.iter().filter(|app| self.placement.processes.iter().any(|run| run.process.app == app.id));
        let read = source_tree(self.host, self.run.parallel).interfaces(placed).await.into_iter().filter_map(|(process, interface)| {
            let address = Address::from(&process);
            let digest = interface.map_or_else(
                |error| {
                    tracing::warn!(process = %address, error = %Report::new(error), "could not read what the process answers");
                    self.state.work_of::<Process>(&address).and_then(|recorded| recorded.api.clone())
                },
                |interface| Some(interface.digest),
            );
            Some((address, digest?))
        });
        read.collect()
    }

    fn applications(&self, interfaces: &BTreeMap<Address, String>) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let apps = self.document.apps.iter().map(|app| {
            let (artifacts, settings) = (self.source(app), self.settings(app)?);
            let runs = self.placement.processes.iter().filter(|run| run.process.app == app.id && !matches!(run.trigger, Trigger::Seed(_)));
            let processes = runs.map(|run| {
                let address = run.address();
                let program = app.process(&run.process.process).map(|process| self.values().process(app, (&run.process.process, process)).specification(self.key)).transpose()?;
                let (routed, api) = (self.placement.is_routed(&address), interfaces.get(&address).cloned());
                let process = Process { artifacts: Some(artifacts.clone()), api, routed, settings: Some(settings), ..process(app, run, program.unwrap_or_default())? };
                Ok((address, process.into()))
            });
            let artifact = match self.artifacts.builds.artifacts.get(app.id.name()) {
                Some(Artifact { image: ImagePlan::Copy(from, inputs), .. }) => work::workloads::Artifacts::Copy { from: digest_of(from), inputs: inputs.clone() },
                _ => artifacts.clone(),
            };
            let source = (StepKind::Artifacts(app.id.name()).into(), artifact.into());
            Ok(processes.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().chain([source]).collect::<Vec<_>>())
        });
        Ok(apps.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().flatten().collect())
    }

    // --- [SERVICES]

    fn servers(&self) -> impl Iterator<Item = (Address, Work)> {
        let instances = self.placement.resources.instances.iter().filter(|instance| matches!(instance.hosting, Hosting::Machines { .. }));
        instances.filter_map(|instance| {
            let fronting = instance.hosting.machines().filter(|_| instance.category == ServiceKind::ReverseProxy);
            let fronts = fronting.flat_map(|on| self.placement.fronted(on)).cloned().collect();
            let server = Server { major: instance.hosting.major(), journal: self.journal(), fronts, ..server(instance, self.state.service_image(instance)?) };
            Some((instance.address().child(Segment::Runtime), server.into()))
        })
    }

    fn containers(&self) -> Result<Vec<(Address, Work)>, serde_json::Error> {
        let containers = self.placement.resources.containers.iter().map(|declared| {
            let (address, program) = (Address::from(&declared.id), self.values().container(declared));
            let credentials = self.state.program_generations(self.values().view(), &program, &self.placement.resources.instances);
            let placed = container(declared, program.specification(self.key)?);
            let container = work::workloads::Container {
                declared: Container { image: self.image(declared.image.as_ref()), ..placed.declared },
                journal: self.journal(),
                routed: self.placement.is_routed(&address),
                credentials,
                imports: self.grants.receipts(&address),
                entrances: self.entrances(&address),
                ..placed
            };
            Ok((address, container.into()))
        });
        containers.collect()
    }

    // --- [DAEMONS]

    async fn daemons(&self) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let daemons = self.placement.resources.daemons.iter().filter(|daemon| self.includes(&self.placement, &(&daemon.id).into())).map(async |declared| {
            let program = self.values().daemon(declared);
            let credentials = self.state.program_generations(self.values().view(), &program, &self.placement.resources.instances);
            let uploaded = match &declared.binary {
                daemon::Binary::Present => None,
                daemon::Binary::File(file) => Some(digest(self.host.root.join(file))),
            };
            let binary_sha256 = OptionFuture::from(uploaded).await.transpose().map_err(|error| DeploymentError::from(error).at(&declared.id))?;
            let daemon = daemon(declared, binary_sha256, program.specification(self.key)?);
            let (address, platform) = (Address::from(&declared.id), self.platform(declared.on.name()));
            let imports = self.grants.receipts(&address);
            Ok((address, work::machines::Daemon { platform, credentials, imports, ..daemon }.into()))
        });
        join_all(daemons).await.into_iter().collect()
    }

    async fn duties(&self) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let (state, environment, instances) = (self.state, self.environment, &self.placement.resources.instances);
        let restoring = lost_machine::Awaited::of(state).addresses(state);
        let readers = self.placement.dependencies.readers().filter_map(|(owner, reader)| restoring.contains(owner).then_some(reader)).collect::<BTreeSet<_>>();
        let is_available = |owner: &Address| !restoring.contains(owner) && !readers.contains(owner);
        let archiving = self.archive_assignments(&self.placement, state, self.key).await?;
        let telemetry = self.telemetry();
        let headers = telemetry.map(|telemetry| self.sealed(&self.supplied(telemetry.headers.values()))).transpose()?;
        let (entrances, collecting) = (ingress::entrances(&self.placement, state), collection::configured(environment));
        let evaluated = monitoring::enabled(environment).then(|| {
            let receivers = self.supplied(environment.alert_receivers().flat_map(AlertReceiver::variables));
            let policy = (&environment.monitoring, &environment.alerts, &environment.objectives, environment.alert_receivers().collect::<Vec<_>>(), receivers);
            Ok::<_, DeploymentError>(self.sealed(&(policy, &entrances, self.probed_routes(&self.placement)?, &collecting))?)
        });
        let evaluated = evaluated.transpose()?;
        let attending = environment.machines.iter().flat_map(|Machine { id, .. }| {
            let followed = instances.iter().filter(|instance| instance.hosting.runs_on(id.name()) && !state.is_written_on(instance, id));
            let followed = followed.flat_map(|instance| &instance.shares).map(|share| &share.owner).collect::<BTreeSet<_>>();
            let relayed = self.placement.relays.iter().filter(|(database, on)| on.contains(id) && is_available(database) && !followed.contains(database));
            let relayed = relayed.map(|(database, _)| database.clone()).collect::<BTreeSet<_>>();
            let monitor = monitoring::needed(environment, id, &entrances).then(|| {
                let is_forwarding = collection::forwards(environment, id);
                let collecting = collecting.as_ref().map(|collection| CollectionSettings {
                    collection: collection.clone(),
                    telemetry: telemetry.filter(|_| is_forwarding).cloned(),
                    credentials: headers.filter(|_| is_forwarding),
                    prometheus: environment.prometheus.clone(),
                });
                Assignment::Monitor(Box::new(MonitorSettings { collecting, alerting: evaluated.filter(|_| monitoring::evaluates(environment, id, &entrances)) }))
            });
            let supervised = supervisor::Settings::new(&self.project, &self.placement, id).map(|_| Assignment::Supervise(self.project.name.clone()));
            let assigned = [(!relayed.is_empty()).then_some(Assignment::Relay(relayed)), supervised, monitor];
            assigned.into_iter().flatten().map(move |assignment| (id, assignment))
        });
        let assigned = archiving.into_iter().chain(attending).collect_vec();
        let release = OptionFuture::from(assigned.first().map(|_| self.host.engine.release_identity())).await.transpose()?.unwrap_or_default();
        let duties = assigned.into_iter().map(|(machine, assignment)| {
            let address = Address::from(machine).child(assignment.duty().into());
            (address, Duty { release: release.clone(), platform: self.platform(machine.name()), assignment }.into())
        });
        Ok(duties.collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKS]

pub(crate) fn process<On: Located + Clone>(app: &App, run: &Run<On>, program: Program) -> Result<Process, DeploymentError> {
    let run = Run { entry: run.command(&app.source)?, on: run.on.places().occupied().into_iter().collect(), ..run.clone() };
    Ok(Process { run, program, .. })
}

pub(crate) fn container<On: Located + Clone>(declared: &Container<Lifecycle<NonZero<u16>>, On>, program: Program) -> work::workloads::Container {
    let stated = Container { image: None, env: BTreeMap::new(), files: BTreeMap::new(), origin: Origin::Create, options: ResourceOptions::default(), on: (), ..declared.clone() };
    work::workloads::Container { on: declared.on.places(), declared: stated, program, .. }
}

pub(crate) fn daemon<On: Located + Clone>(declared: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>, binary_sha256: Option<[u8; 32]>, program: Program) -> work::machines::Daemon {
    let stated = Daemon { env: BTreeMap::new(), files: BTreeMap::new(), origin: Origin::Create, options: ResourceOptions::default(), on: (), ..declared.clone() };
    work::machines::Daemon { on: declared.on.places(), declared: stated, binary_sha256, program, .. }
}

pub(crate) fn server<H: Located + Clone>(instance: &Instance<H>, image: ImageDigest) -> Server {
    let Instance { hosting, category, memory, cpus, volume, settings, .. } = instance.clone();
    Server { category, on: hosting.places(), image, memory, cpus, volume, settings, .. }
}

pub(crate) fn shares<H>(instances: &[Instance<H>], schemas: BTreeMap<Address, String>) -> impl Iterator<Item = (Address, Work)> {
    instances.iter().flat_map(|instance| &instance.shares).flat_map(move |share| {
        let (owner, schema) = (&share.owner, schemas.get(&share.owner).cloned());
        let replicas = match share.kind {
            ShareKind::Database { .. } => share.replicas,
            ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => 0,
        };
        let messages = share.kind.messages().filter(|message| message.name != *owner && message.delivery.is_stored());
        let messages = messages.map(|message| (message.name.clone(), Message { name: message.native_name.clone(), store: owner.clone(), delivery: message.delivery.clone() }.into())).collect_vec();
        iter::chain(messages, [(owner.clone(), work::databases::Share { declared: Share { replicas, ..share.clone() }, schema }.into())])
    })
}

fn digest_of(image: &PinnedImage) -> ImageDigest { ImageDigest { reference: image.reference.clone(), digest: image.digest.clone() } }

// --- [CONFLICTS]

impl Snapshot {
    pub(crate) fn service_image(&self, instance: &Instance<Hosting>) -> Option<ImageDigest> {
        let installed = self.postgres_installation(instance).ok().flatten().map(|installation| zirbana_placement::catalog::postgres_image(&installation).clone());
        installed.or_else(|| Some(instance.hosting.engine()?.image().clone()))
    }

    fn postgres_installation(&self, instance: &Instance<Hosting>) -> Result<Option<Installation>, DeploymentError> {
        let stored = self.services.instances.get(instance.name()).and_then(|held| held.cluster()).map(|cluster| &cluster.installation);
        let requested = instance.postgres_installation().and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
        requested.map_err(crate::services::postgres::invalid(instance.name()))
    }

    pub(crate) fn placement_conflicts(&self, placement: &Placement, topology: &Topology<'_>) -> Vec<DeploymentError> {
        let (instances, volumes) = (&placement.resources.instances, &placement.resources.volumes);
        let (replicas, copies) = (self.placed_replicas(placement), self.copies().collect::<BTreeSet<_>>());
        let release = |owner: &Address| if let Some(StepKind::Process(app, _)) = StepKind::of(owner) { Some(StepKind::Release(app).into()) } else { None };
        let follows = |server: &Address| {
            let replicated = placement.instance(server).filter(|instance| self.is_replicated(instance));
            replicated.is_some_and(|instance| self.writer_of(instance).is_some_and(|writer| instance.hosting.runs_on(writer.name())))
        };
        let runs = |replica: &Replica| match release(&replica.owner) {
            _ if follows(&replica.owner) => false,
            Some(_) => replica.target.as_ref().is_some_and(|on| copies.contains(&(&replica.owner, on, replica.number))),
            None => self.record(&replica.owner).is_some_and(|record| !record.is_vacant()) || self.services.server(&replica.owner).is_some(),
        };
        let moved = self.volumes.stranded(&replicas, runs).map(|(owner, reason)| (release(owner).unwrap_or_else(|| owner.clone()), RecordError::Retained(nev![reason]).into()));
        let (_, misplaced) = self.services.clone().place(instances);
        let invalid = instances.iter().filter_map(|instance| Some((instance.address(), self.postgres_installation(instance).err()?)));
        let relocated = volumes.iter().filter_map(|volume| Some((Address::from(&volume.id), volumes::require_in_place(&self.volumes, volume, volume.on.0.keys().next().cloned()).err()?.into())));
        let storage = instances.iter().filter_map(|instance| {
            let reason = self.services.storage_conflict(&self.volumes, instance)?;
            Some((instance.address().child(Segment::Runtime), DeploymentError::reported(FailureClass::Refused, reason)))
        });
        let refused = moved.chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).chain(invalid).chain(relocated).chain(storage).chain(topology.unattachable());
        refused.map(|(owner, error): (Address, DeploymentError)| error.at(owner)).collect()
    }

    pub(crate) fn placed_replicas(&self, placement: &Placement) -> BTreeSet<Replica> {
        let copies = placement.processes.iter().filter(|run| !run.trigger.is_task()).flat_map(|run| {
            let (owner, machines) = (run.address(), run.on.running().filter(|(target, _)| target.try_as_machine_ref().is_some()));
            let numbered = machines.flat_map(|(target, copies)| {
                let recorded = self.replicas.get(&owner).into_iter().flat_map(|replicas| replicas.numbers(target));
                let numbers = recorded.chain((1..).filter_map(NonZero::new)).unique().take(copies.get());
                numbers.map(|number| Replica { owner: owner.clone(), target: Some(target.clone()), number: Some(number) }).collect_vec()
            });
            numbered.collect_vec()
        });
        let replica = |owner: Address, on: &Id<{ Kind::Machine }>| Replica { owner, target: Some(on.clone().into()), number: None };
        let servers = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| replica(instance.address(), on)));
        let lasting = placement.resources.containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable));
        copies.chain(servers).chain(lasting.map(|container| replica((&container.id).into(), &container.on))).collect()
    }
}

// --- [SELECTION]

impl Planner<'_> {
    pub(crate) fn reaches(&self, placement: &Placement, subject: &Subject) -> bool {
        self.is_about(&placement.selection, &placement.routes, |machine| is_needed(&placement.selection, &machine.into()), subject)
    }

    pub(super) fn is_about(&self, selection: &Selection, routes: &[Addressed], may_run: impl Fn(&Id<{ Kind::Machine }>) -> bool, subject: &Subject) -> bool {
        let Subject::Declared(address) = subject else { return true };
        let is_covered = || address.ancestors().any(|above| is_needed(selection, &above));
        self.is_whole()
            || match address.root() {
                Segment::Environment(_) => true,
                Segment::Machine(name) => Id::try_from(name.clone()).is_ok_and(|machine| may_run(&machine)) || is_covered(),
                Segment::Network(name) => self.environment.networks.iter().filter(|network| network.id.name() == name).flat_map(|network| &network.subnets).flat_map(Subnet::members).any(may_run),
                Segment::Zone(domain) => routes.iter().any(|routed| {
                    let is_served = routed.route.edge.is_some() || address.segments().len() == 1;
                    routed.zone.id().domain() == domain && routed.is_published() && is_served && routed.route.target.declared().is_some_and(|target| selection.includes(target))
                }),
                Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_) => {
                    let mut assets = self.environment.assets().filter(|asset| asset.address().contains(address)).filter_map(|asset| asset.attachment().or(asset.machine()));
                    assets.any(may_run)
                }
                _ => is_covered(),
            }
    }
}

fn is_needed(selection: &Selection, address: &Address) -> bool { matches!(selection.role(address), Some(Role::Included | Role::Required)) }

// --- [FILES]

async fn digest(file: PathBuf) -> io::Result<[u8; 32]> { spawn_blocking(move || zirbana_filesystem::digest(fs_err::File::open(file)?)).await? }
