use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::app::source::{ImageDigest, Source};
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::{self, Daemon};
use zirbana::declaration::Lookup;
use zirbana::hosting::ServiceKind;
use zirbana::machine::{Machine, assets::Asset};
use zirbana::names::VariableName;
use zirbana::overrides::Override;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::route::Addressed;
use zirbana::{names::Name, network::Vpc};
use zirbana_placement::candidates::{Located, Stage};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources::{Resources, Run};
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::installation::Installation;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_state::records::Fingerprint;

use crate::application::artifacts::{Artifact, ImagePlan};
use crate::application::sources::source_tree;
use crate::containers::volumes;
use crate::continuity::lost_machine;
use crate::definition::values::Values;
use crate::machines::supervisor;
use crate::network::Topology;
use crate::network::ingress;
use crate::observation::collection;
use crate::observation::monitoring::Alerting;
use crate::observation::monitoring::roles::Roles;
use crate::plan::inventory::Inventory;
use crate::plan::{Artifacts, Planner, graph};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::release::Replica;
use crate::state::work::databases::Message;
use crate::state::work::duties::{Assignment, CollectionSettings, Duty, MonitorSettings};
use crate::state::work::servers::Server;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::Process;
use crate::state::work::{self, Work};
use crate::state::{Snapshot, sealed};
use crate::{DeploymentError, FailureClass};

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
        let (binaries, duties, interfaces) = tokio::join!(self.binaries(), self.duties(), self.interfaces());
        let apps = self.document.apps.iter().map(|app| Ok((&app.id, (self.source(app), self.settings(app)?)))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let (binaries, placement) = (binaries?, &self.placement);
        let credentials = |program| self.state.program_generations(&self.view, &program, &placement.resources.instances);
        let placed = declared(placement, self.values(), self.key, &self.artifacts.schemas)?.into_iter().map(|(address, work)| {
            let work = match work {
                Work::Server(server) => {
                    let fronting = server.on.machines().filter(|_| server.category == ServiceKind::ReverseProxy);
                    let fronts = fronting.flat_map(|on| placement.fronted(on)).cloned().collect();
                    let image = placement.instance(&address).and_then(|instance| self.state.service_image(instance));
                    Server { image: image.unwrap_or(server.image), journal: self.journal(), fronts, ..server }.into()
                }
                Work::Container(container) if let Some(stated) = placement.container(&address) => work::workloads::Container {
                    declared: Container { image: self.image(stated.image.as_ref()), ..container.declared },
                    journal: self.journal(),
                    routed: placement.is_routed(&address),
                    credentials: credentials(self.values().container(stated)),
                    imports: self.grants.receipts(&address),
                    entrances: self.entrances(&address),
                    ..container
                }
                .into(),
                Work::Daemon(daemon) if let Some(stated) = placement.daemon(&address) => work::machines::Daemon {
                    platform: self.platform(stated.on.name()),
                    binary_sha256: binaries.get(&address).copied(),
                    credentials: credentials(self.values().daemon(stated)),
                    imports: self.grants.receipts(&address),
                    ..daemon
                }
                .into(),
                Work::Process(process) if let Some((source, settings)) = apps.get(&process.run.process.app) => {
                    let (api, routed) = (interfaces.get(&address).cloned(), placement.is_routed(&address));
                    Process { artifacts: Some(source.clone()), api, routed, settings: Some(*settings), ..process }.into()
                }
                work => work,
            };
            (address, work)
        });
        let artifacts = apps.iter().map(|(app, (source, _))| {
            let artifact = match self.artifacts.builds.artifacts.get(app.name()) {
                Some(Artifact { image: ImagePlan::Copy(from, inputs), .. }) => work::workloads::Artifacts::Copy { from: digest_of(from), inputs: inputs.clone() },
                _ => source.clone(),
            };
            (StepKind::Artifacts(app.name()).into(), artifact.into())
        });
        Ok(placed.chain(artifacts).chain(duties?).collect())
    }

    fn sealed(&self, value: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { sealed(self.key, value) }

    fn supplied<'name>(&self, names: impl IntoIterator<Item = &'name VariableName>) -> BTreeMap<String, Option<&str>> {
        names.into_iter().map(|name| (name.to_string(), self.secrets.names.get(name.as_ref()).map(ExposeSecret::expose_secret))).collect()
    }

    fn image(&self, reference: &Reference) -> Option<ImageDigest> { self.artifacts.images.get(reference).map(digest_of) }

    fn platform(&self, machine: &Name) -> Option<String> { self.inventory.platform(machine).map(|platform| platforms::display(&platform).to_string()) }

    fn journal(&self) -> bool { self.project.journal.is_some() }

    fn entrances(&self, program: &Address) -> BTreeSet<Id<{ Kind::Machine }>> { self.connectivity(&self.placement, self.state, self.inventory.into()).resolving_entrances(program) }

    // --- [APPLICATIONS]

    fn source(&self, app: &App) -> work::workloads::Artifacts {
        use work::workloads::Artifacts::{Captured, Checkout, Image};

        let (builds, name) = (&self.artifacts.builds, app.id.name());
        match (&app.source, builds.artifacts.get(name).and_then(Artifact::inputs)) {
            (Source::Image(source), _) => Image(self.image(&source.reference.reference)),
            (_, Some(inputs)) => Captured(inputs),
            (_, None) => Checkout(builds.opened().map(|sources| sources.tree().to_string())),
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

    // --- [DAEMONS]

    async fn binaries(&self) -> Result<BTreeMap<Address, [u8; 32]>, DeploymentError> {
        let included = self.placement.resources.daemons.iter().filter(|daemon| self.includes(&self.placement.selection, &(&daemon.id).into()));
        let uploaded = included.filter_map(|daemon| match &daemon.binary {
            daemon::Binary::Present => None,
            daemon::Binary::File(file) => Some((&daemon.id, self.host.root.join(file))),
        });
        let digested = uploaded.map(async |(daemon, file)| Ok((daemon.into(), digest(file).await.map_err(|error| DeploymentError::from(error).at(daemon))?)));
        DeploymentError::settled(digested).await
    }

    async fn duties(&self) -> Result<Vec<(Address, Work)>, DeploymentError> {
        let (state, environment, instances) = (self.state, self.environment, &self.placement.resources.instances);
        let restoring = lost_machine::Awaited::of(state).addresses(state);
        let readers = self.placement.dependencies.readers().filter_map(|(owner, reader)| restoring.contains(owner).then_some(reader)).collect::<BTreeSet<_>>();
        let is_available = |owner: &Address| !restoring.contains(owner) && !readers.contains(owner);
        let archiving = self.archive_assignments(&self.placement, state, self.key).await?;
        let telemetry = self.telemetry();
        let headers = telemetry.map(|telemetry| self.sealed(&self.supplied(telemetry.headers.values()))).transpose()?;
        let (roles, collecting) = (Roles::new(environment, &ingress::entrances(&self.placement, state)), collection::configured(environment));
        let monitors = environment.machines.iter().map(|machine| &machine.id).filter(|id| roles.is_needed(id)).map(|id| {
            let is_forwarding = roles.judges(id);
            let collecting = collecting.as_ref().map(|collection| CollectionSettings {
                collection: collection.clone(),
                telemetry: telemetry.filter(|_| is_forwarding).cloned(),
                credentials: headers.filter(|_| is_forwarding),
                prometheus: environment.prometheus.clone(),
            });
            let alerting = Alerting::new(self, &self.placement, &roles, id)?.map(|alerting| self.sealed(&alerting)).transpose()?;
            Ok::<_, DeploymentError>((id, Assignment::Monitor(Box::new(MonitorSettings { collecting, alerting }))))
        });
        let monitors = monitors.collect::<Result<Vec<_>, _>>()?;
        let attending = environment.machines.iter().flat_map(|Machine { id, .. }| {
            let followed = instances.iter().filter(|instance| instance.hosting.runs_on(id.name()) && !state.is_written_on(instance, id));
            let followed = followed.flat_map(|instance| &instance.shares).map(|share| &share.owner).collect::<BTreeSet<_>>();
            let relayed = self.placement.relays.iter().filter(|(database, on)| on.contains(id) && is_available(database) && !followed.contains(database));
            let relayed = relayed.map(|(database, _)| database.clone()).collect::<BTreeSet<_>>();
            let supervised = supervisor::Settings::new(self, &self.placement, id).map(|_| Assignment::Supervise(self.project.name.clone()));
            let assigned = [(!relayed.is_empty()).then_some(Assignment::Relay(relayed)), supervised];
            assigned.into_iter().flatten().map(move |assignment| (id, assignment))
        });
        let assigned = chain!(archiving, attending, monitors).collect_vec();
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

pub(crate) fn unstartable<On>(runs: &[Run<On>], document: &Document) -> impl Iterator<Item = DeploymentError> {
    runs.iter().filter_map(|run| run.command(&document.apps.find(&run.process.app)?.source).err()).map(DeploymentError::from)
}

pub(crate) fn declared<On: Stage>(
    Intent { resources, processes, .. }: &Intent<On>,
    values: Values<'_>,
    key: &SecretString,
    schemas: &SchemaInputs,
) -> Result<BTreeMap<Address, Work>, DeploymentError> {
    let Resources { containers, daemons, instances, .. } = resources;
    let servers = instances.iter().filter_map(|instance| {
        let engine = instance.hosting.engine()?;
        let Instance { hosting, category, memory, cpus, volume, settings, .. } = instance.clone();
        let server = Server { category, on: hosting.places(), image: engine.image().clone(), major: engine.major(), memory, cpus, volume, settings, .. };
        Some((instance.address().child(Segment::Runtime), server.into()))
    });
    let digests = schemas.digests();
    let shares = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| {
        let owner = &share.owner;
        let replicas = match share.kind {
            ShareKind::Database { .. } => share.replicas,
            ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => 0,
        };
        let messages = share.kind.messages().filter(|message| message.name != *owner && message.delivery.is_stored());
        let messages = messages.map(|message| (message.name.clone(), Message { name: message.native_name.clone(), store: owner.clone(), delivery: message.delivery.clone() }.into()));
        let stored = work::databases::Share { declared: Share { replicas, ..share.clone() }, schema: digests.get(owner).cloned() };
        messages.chain([(owner.clone(), stored.into())])
    });
    let containers = containers.iter().map(|container| {
        let (on, program) = (container.on.places(), values.container(container).specification(key)?);
        let declared = Container { image: None, env: BTreeMap::new(), files: BTreeMap::new(), origin: Origin::Create, options: ResourceOptions::default(), on: (), ..container.clone() };
        Ok(((&container.id).into(), work::workloads::Container { on, declared, program, .. }.into()))
    });
    let daemons = daemons.iter().map(|daemon| {
        let (on, program) = (daemon.on.places(), values.daemon(daemon).specification(key)?);
        let declared = Daemon { env: BTreeMap::new(), files: BTreeMap::new(), origin: Origin::Create, options: ResourceOptions::default(), on: (), ..daemon.clone() };
        Ok(((&daemon.id).into(), work::machines::Daemon { on, declared, program, .. }.into()))
    });
    let runs = processes.iter().filter(|run| !matches!(run.trigger, Trigger::Seed(_))).filter_map(|run| {
        let app = values.document.apps.find(&run.process.app)?;
        app.process(&run.process.process).map(|_| (run, app))
    });
    let processes = runs.map(|(run, app)| {
        let (entry, program) = (run.command(&app.source).ok().flatten(), values.process(app, &run.process.process).specification(key)?);
        let on = run.on.places().occupied().into_iter().collect();
        Ok((run.address(), Process { run: Run { entry, on, ..run.clone() }, program, .. }.into()))
    });
    let programs = containers.chain(daemons).chain(processes).collect::<Result<Vec<(Address, Work)>, DeploymentError>>()?;
    Ok(servers.chain(shares).chain(programs).collect())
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
        let (replicas, copies) = (self.placed_replicas(placement), self.copies().map(|(process, _, member)| (process, &member.on, member.copies.number)).collect::<BTreeSet<_>>());
        let release = |owner: &Address| if let Some(StepKind::Process(app, _)) = StepKind::of(owner) { Some(StepKind::Release(app).into()) } else { None };
        let follows = |server: &Address| {
            let replicated = placement.instance(server).filter(|instance| self.is_replicated(instance));
            replicated.is_some_and(|instance| self.writer_of(instance).is_some_and(|writer| instance.hosting.runs_on(writer.name())))
        };
        let runs = |replica: &Replica| match release(&replica.owner) {
            _ if follows(&replica.owner) => false,
            Some(_) => replica.target.as_ref().is_some_and(|on| copies.contains(&(&replica.owner, on, replica.number))),
            None => !self.is_vacant(&replica.owner) || self.services.server(&replica.owner).is_some(),
        };
        let moved = self.volumes.stranded(&replicas, runs).filter_map(|(owner, reason)| Some((release(owner).unwrap_or_else(|| owner.clone()), DeploymentError::retained([reason]).err()?)));
        let misplaced = self.services.clone().place(instances);
        let invalid = instances.iter().filter_map(|instance| Some((instance.address(), self.postgres_installation(instance).err()?)));
        let relocated = volumes.iter().filter_map(|volume| Some((Address::from(&volume.id), volumes::require_in_place(&self.volumes, volume, volume.on.0.keys().next().cloned()).err()?)));
        let storage = instances.iter().filter_map(|instance| {
            let reason = self.services.storage_conflict(&self.volumes, instance)?;
            Some((instance.address().child(Segment::Runtime), DeploymentError::reported(FailureClass::Refused, reason)))
        });
        let refused = moved.chain(misplaced).chain(invalid).chain(relocated).chain(storage).chain(topology.unattachable());
        refused.map(|(owner, error)| error.at(owner)).collect()
    }

    pub(crate) fn placed_replicas(&self, placement: &Placement) -> BTreeSet<Replica> {
        let copies = placement.processes.iter().filter(|run| !run.trigger.is_task()).flat_map(|run| {
            let (owner, machines) = (run.address(), run.on.running().filter(|(target, _)| target.try_as_machine_ref().is_some()));
            let numbered = machines.flat_map(|(target, copies)| {
                let numbers = self.replicas_of(&owner).numbers(target).chain((1..).filter_map(NonZero::new)).unique().take(copies.get());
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
    pub(crate) fn reaches(&self, placement: &Placement, address: &Address) -> bool {
        self.is_about(&placement.selection, &placement.routes, |machine| is_needed(&placement.selection, &machine.into()), address)
    }

    pub(super) fn is_about(&self, selection: &Selection, routes: &[Addressed], may_run: impl Fn(&Id<{ Kind::Machine }>) -> bool, address: &Address) -> bool {
        let is_covered = || address.ancestors().any(|above| is_needed(selection, &above));
        self.is_whole()
            || match address.root() {
                Segment::Environment(_) => true,
                Segment::Machine(name) => may_run(&name.clone().into()) || is_covered(),
                Segment::Network(name) => self.find::<Vpc>(name).is_some_and(|network| self.environment.members(network, None).any(|machine| may_run(&machine.id))),
                Segment::Zone(domain) => routes.iter().any(|routed| {
                    let is_served = routed.route.edge.is_some() || address.segments().len() == 1;
                    routed.zone.id().domain() == domain && routed.is_published() && is_served && routed.route.target.declared().is_some_and(|target| selection.includes(target))
                }),
                Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_) => self.environment.asset(&address.owner()).and_then(Asset::machine).is_some_and(may_run),
                _ => is_covered(),
            }
    }
}

fn is_needed(selection: &Selection, address: &Address) -> bool { matches!(selection.role(address), Some(Role::Included | Role::Required)) }

// --- [FILES]

async fn digest(file: PathBuf) -> io::Result<[u8; 32]> { spawn_blocking(move || zirbana_filesystem::digest(fs_err::File::open(file)?)).await? }
