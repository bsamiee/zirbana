use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, serde_as};
use zirbana::View;
use zirbana::app::App;
use zirbana::app::process::Probe;
use zirbana::backups::Backups;
use zirbana::daemon::Daemon;
use zirbana::diagnostics::Diagnostic;
use zirbana::errors::{Site, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Name, VariableName};
use zirbana::overrides::{DataOwner, ExternalEndpoint, SchemaAuthority};
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, RecordedAddress, Rewrite, Segment};
use zirbana::route::{Addressed, Ingress};
use zirbana::volume::Volume;
use zirbana::{app::source::Source, container::Container};
use zirbana_placement::candidates::{Assignment, Located, Stage};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::placement::Intent;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::resources::{Resources, Run};
use zirbana_placement::scheduling::Choice;
use zirbana_placement::selection::{Selection, Target};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_provisioning::graph::{Graph, Reason, Wait};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::Scope;
use zirbana_state::records::Fingerprint;

use crate::application::image::{Artifact, ImagePlan, Supply};
use crate::continuity::Coverage;
use crate::definition::disclosure::{Disclosable, Printable, Withheld};
use crate::errors::failure::report;
use crate::grants::imports::ImportReport;
use crate::host::ownership::ServiceRole;
use crate::notes::Note;
use crate::plan::Provenance;
use crate::plan::inventory::Inventory;
use crate::plan::rollouts::Rollout;
use crate::plan::values::Inputs;
use crate::services::postgres::queues;
use crate::services::readiness;
use crate::state::work::steps::StepKind;
use crate::state::work::{Disclosed, Infrastructure};
use crate::{Cause, Classified, DeploymentError, FailureClass, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

mod display;
pub mod local;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENVIRONMENT]

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Plan {
    pub backend: Name,
    pub environment: Name,
    #[serde(flatten)]
    pub provenance: Provenance,
    #[schemars(with = "Option<Graph<Disclosed>>")]
    pub changes: Option<Changes> = None,
    #[serde(rename = "awaitingRestore", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub awaiting_restore: BTreeMap<Address, BTreeMap<Producer, Wait>> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<RecordedAddress, ImportReport> = BTreeMap::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift: Option<crate::plan::drift::Report> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rollouts: BTreeMap<Name, Rollout> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "Selection::is_empty")]
    pub selection: Selection = Selection(BTreeMap::new()),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices: BTreeMap<Address, Choice> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exec: BTreeMap<Name, Vec<Name>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed: BTreeMap<String, ObservedContainer> = BTreeMap::new(),
    pub applications: BTreeMap<Name, Application>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artifacts: BTreeMap<Name, AppImage> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<Address, Inputs> = BTreeMap::new(),
    pub instances: BTreeMap<Name, Service>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Placed<Volume>>,
    pub containers: Vec<Placed<Container>>,
    pub daemons: Vec<Placed<Daemon<Scope>>>,
    pub basis: Option<Fingerprint> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub schemas: BTreeMap<Address, String> = BTreeMap::new(),
    pub ingress: Option<Box<Withheld<Ingress>>>,
    #[serde(flatten)]
    pub archiving: Option<Box<Archiving>> = None,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<Addressed>,
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub images: Vec<PinnedImage> = Vec::new(),
    #[serde(flatten)]
    pub inventory: Box<Inventory>,
}

impl Plan {
    pub fn new<On: Stage>(view: &View<'_>, intent: &Intent<On>) -> Self
    where for<'server> Hosting<BTreeSet<Id<{ Kind::Machine }>>>: From<&'server On::Server> {
        let (Resources { containers, daemons, instances, volumes }, is_local) = (&intent.resources, view.environment.is_local());
        let on = |placed: &dyn Located| placed.places().occupied();
        let runs = intent.processes.iter().map(|run| (run.process.app.clone(), [Run { on: Assignment(on(&run.on)), ..run.clone() }]));
        let (bindings, mut runs) = (Bindings::new(instances), grouped::<_, _, Vec<_>>(runs));
        let applications = view.document.apps.iter().filter_map(|app| Some((app.id.name().clone(), Application::new(view, app, runs.remove(&app.id)?, &bindings))));
        let started = |app: &App| {
            let selected = intent.select(&BTreeSet::from([Target::Command(Address::from(&app.id))]));
            selected.map_or_default(|selected| selected.resources.instances.into_iter().map(|instance| instance.name).collect())
        };
        let proxy = instances.iter().find(|instance| is_local && instance.category == ServiceKind::ReverseProxy).map(Instance::name);
        Self {
            backend: view.document.backend.clone(),
            environment: view.environment.id.name().clone(),
            provenance: Provenance::default(),
            exec: view.document.apps.iter().filter(|_| is_local).map(|app| (app.id.name().clone(), started(app))).collect(),
            applications: applications.collect(),
            instances: instances.iter().map(|instance| (instance.name().clone(), Service::new(instance, is_local, proxy))).collect(),
            volumes: volumes.iter().map(|volume| Placed { declared: Volume { on: (), ..volume.clone() }.into(), on: on(&volume.on).into_keys().collect() }).collect(),
            containers: containers.iter().map(|container| Placed { declared: Container { on: (), ..container.clone() }.into(), on: on(&container.on).into_keys().collect() }).collect(),
            daemons: daemons.iter().map(|daemon| Placed { declared: Daemon { on: (), ..daemon.clone() }.into(), on: on(&daemon.on).into_keys().collect() }).collect(),
            ingress: view.environment.ingress.clone().map(|ingress| Box::new(ingress.into())),
            routes: intent.routes.clone(),
            inventory: Box::default(),
            ..
        }
    }

    pub fn is_partial(&self) -> bool { self.unresolved().next().is_some() }

    pub fn unresolved(&self) -> impl Iterator<Item = Cause> {
        let unconnected = self
            .selected_apps()
            .flat_map(|(_, app)| app.resources.values().filter_map(|need| if let Supplier::Unresolved { unresolved } = &need.supplier { Some((need.address.clone(), unresolved)) } else { None }));
        let unconnected = unconnected.map(|(needing, failure)| {
            let is_located = failure.causes().all(|cause| cause.site().is_some());
            if is_located { failure.clone() } else { failure.clone().at(needing) }
        });
        let archives = self.lacks_archives().then(|| {
            let backup = Site::from(Segment::Environment(self.environment.clone())).key("backup");
            DeploymentError::from(backup.refuse("a schedule needs durable data on a machine of this environment"))
        });
        self.inventory.unresolved().chain(unconnected.chain(archives).flat_map(|failure| failure.causes().cloned().collect_vec()))
    }

    pub(crate) fn failures(&self) -> impl Iterator<Item = &DeploymentError> { self.inventory.unscheduled.iter().chain(&self.inventory.failures) }
    pub(crate) fn lacks_archives(&self) -> bool {
        self.archiving.as_deref().is_some_and(|Archiving { backup, coverage }| coverage.lacks_data() && backup.as_ref().is_some_and(|backup| backup.schedule.is_some()))
    }

    pub(crate) fn joining_builders(&self) -> impl Iterator<Item = &Address> {
        let meshed = self.inventory.notes.iter().filter(|_| self.inventory.mesh.is_some());
        meshed.filter_map(|note| if let Note::OrderedBuilder { pool, .. } = note { Some(pool) } else { None })
    }

    pub(crate) fn resolved(self) -> Result<Self, DeploymentError> { if self.is_partial() { Err(PartialPlan(Arc::new(self)).into()) } else { Ok(self) } }

    fn selected_apps(&self) -> impl Iterator<Item = (&Name, &Application)> {
        self.applications.iter().filter(|(app, _)| self.selection.is_empty() || self.selection.includes(&Segment::App((*app).clone()).into()))
    }

    fn described(&self) -> impl Iterator<Item = (&Address, &[Id<{ Kind::App }>])> {
        let changed = self.changes.iter().flat_map(|graph| graph.changes()).filter(|change| matches!(&change.reason, Reason::Declared(fields) if fields.contains("api")));
        let described = changed.filter_map(|change| {
            let Some(StepKind::Process(app, process)) = StepKind::of(&change.address) else { return None };
            Some((&change.address, self.applications.get(app)?.processes.get(process)?.callers.as_slice()))
        });
        described.filter(|(_, callers)| !callers.is_empty())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the plan for `{}` has unresolved parts{}", _0.environment, _0.unresolved().format_with("", |cause, out| out(&format_args!("\n{cause}"))))]
pub struct PartialPlan(pub Arc<Plan>);

impl Classified for PartialPlan {
    fn class(&self) -> FailureClass { self.0.unresolved().map(|cause| cause.class()).min().unwrap_or(FailureClass::Refused) }
    fn next(&self, _: Option<&Name>) -> Option<SuggestedCall> { self.0.failures().find_map(DeploymentError::advice) }
    fn diagnostics(&self) -> Vec<Diagnostic<String>> { self.0.failures().flat_map(DeploymentError::diagnostics).collect() }
}

#[derive(Clone, derive_more::Debug, derive_more::Deref)]
#[debug("Changes")]
pub struct Changes(pub Graph<Infrastructure>);

impl Printable for Changes {}

impl Serialize for Changes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Disclosed::graph(self.0.clone()).serialize(serializer) }
}

#[report(derive_more::Deref)]
#[serde(bound(deserialize = "T: Rewrite + Disclosable + Deserialize<'de>"))]
#[schemars(rename = "Placed_{T}")]
pub struct Placed<T> {
    #[deref(forward)]
    #[serde(flatten)]
    pub declared: Withheld<T>,
    pub on: BTreeSet<ComputeTarget>,
}

#[report]
pub struct Archiving {
    pub backup: Option<Withheld<Backups>> = None,
    #[serde(rename = "backupCoverage")]
    pub coverage: Coverage,
}

// --- [WORKLOADS]

#[report(Clone, PartialEq, Eq)]
pub enum AppImage {
    Build {
        capture: String,
        sources: BTreeMap<String, BuildSource>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        builders: BTreeMap<String, String>,
    },
    Copy {
        from: String,
    },
    Image {
        image: String,
    },
    Open {
        reason: String,
    },
    Transfer {
        images: BTreeMap<Name, MachineImage>,
    },
}

impl From<&Artifact<'_>> for AppImage {
    fn from(artifact: &Artifact<'_>) -> Self {
        match &artifact.image {
            ImagePlan::Build { sources: Err(waits_for), .. } | ImagePlan::Open { platforms: Err(waits_for), .. } => Self::Open { reason: waits_for.to_string() },
            ImagePlan::Open { platforms: Ok(_), .. } => Self::Open { reason: "no Docker answers that could read its project".to_owned() },
            ImagePlan::Build { capture, sources: Ok(sources), former, builders } => {
                let sources = sources.iter().map(|(input, pin)| {
                    let former = former.as_ref().and_then(|former| former.get(input)).filter(|former| *former != pin).map(ToString::to_string);
                    (input.to_owned(), BuildSource { pin: pin.to_string(), former })
                });
                Self::Build {
                    capture: capture.digest().to_string(),
                    sources: sources.collect(),
                    builders: builders.iter().map(|(platform, builder)| (platform.clone(), builder.name.clone())).collect(),
                }
            }
            ImagePlan::Copy { from, .. } => Self::Copy { from: from.to_string() },
            ImagePlan::Finished(image, _) => Self::Image { image: image.to_string() },
            ImagePlan::Supplied(_) => {
                let sent = |Supply { image, holder }: &Supply| MachineImage { image: image.to_string(), from: holder.as_ref().map(|holder| holder.machine.clone()) };
                let images = artifact.supplies.iter().map(|(machine, supply)| (machine.clone(), sent(supply)));
                Self::Transfer { images: images.collect() }
            }
        }
    }
}

#[report(Clone, PartialEq, Eq)]
pub struct BuildSource {
    pub pin: String,
    pub former: Option<String> = None,
}

#[report(Clone, PartialEq, Eq)]
pub struct MachineImage {
    pub image: String,
    pub from: Option<Name> = None,
}

#[report]
pub struct Application {
    pub source: String,
    pub access: Option<String>,
    pub resources: BTreeMap<String, Resource>,
    pub processes: BTreeMap<Name, Process>,
}

impl Application {
    fn new<'definition, P>(view: &View<'definition>, app: &'definition App, runs: Vec<Run>, bindings: &Bindings<'definition, P>) -> Self {
        let (source, access) = match &app.source {
            Source::Files(files) => (format!("files at {}", files.folder.display()), "loopback"),
            Source::Base(base) => (format!("build at {}", base.folder().display()), "bridge"),
            Source::Dockerfile(source) => (format!("Dockerfile at {}", source.path.display()), "bridge"),
            Source::Image(image) => (image.reference.to_string(), "bridge"),
        };
        let resources = bindings.resolve(view, app).map(|(connection, binding)| {
            let supplier = match binding {
                Ok(Binding::Service(binding)) => Supplier::Service { instance: binding.instance.name().clone(), owner: binding.share.owner.clone() },
                Ok(Binding::Process(process)) => Supplier::Process { process: process.clone() },
                Ok(Binding::Endpoint(ExternalEndpoint { owner, account, schema, .. })) => Supplier::Endpoint { owner: owner.clone(), account: account.clone(), schema: *schema },
                Ok(Binding::Granted(contract)) => Supplier::Granted { contract: contract.clone() },
                Err(unresolved) => Supplier::Unresolved { unresolved: unresolved.into() },
            };
            let (variables, interface) = (connection.fields().map(|field| field.variable).collect(), connection.interface());
            (connection.key.to_string(), Resource { address: connection.address(), category: interface.kind(), role: interface.role().map(str::to_owned), variables, supplier })
        });
        let processes = runs.into_iter().map(|run| {
            let (entry, unavailable) = run.command(&app.source).map_or_else(|error| (None, Some(error.into())), |entry| (entry, None));
            let callers = view.document.callers(&run.process).map(|app| app.id.clone()).collect();
            (run.process.process.clone(), Process { run: Run { entry, ..run }, callers, unavailable })
        });
        Self { source, access: view.environment.is_local().then(|| access.to_owned()), resources: resources.collect(), processes: processes.collect() }
    }
}

#[report]
pub struct Resource {
    pub address: Address,
    pub category: ServiceKind,
    pub role: Option<String>,
    pub variables: Vec<VariableName>,
    #[serde(flatten)]
    pub supplier: Supplier,
}

#[derive(Debug, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Supplier {
    #[display("on {instance}")]
    Service { instance: Name, owner: Address },
    #[display("from {process}")]
    Process { process: ProcessReference },
    #[display("at an endpoint of {owner}")]
    Endpoint { owner: DataOwner, account: Option<ProviderName>, schema: SchemaAuthority },
    #[display("granted as {contract}")]
    Granted { contract: RecordedAddress },
    #[display("unresolved ({unresolved})")]
    Unresolved { unresolved: DeploymentError },
}

#[report]
pub struct Process {
    #[serde(flatten)]
    pub run: Run,
    pub callers: Vec<Id<{ Kind::App }>> = Vec::new(),
    pub unavailable: Option<DeploymentError>,
}

#[report]
pub struct ObservedContainer {
    #[schemars(with = "Option<String>")]
    pub status: Option<ContainerStateStatusEnum>,
    #[schemars(with = "Option<String>")]
    pub health: Option<HealthStatusEnum>,
    pub exit_code: Option<i64>,
    pub ports: BTreeMap<String, Vec<core::net::SocketAddr>>,
}

#[serde_as]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Service {
    #[serde(flatten)]
    pub instance: Instance<Hosting<BTreeSet<Id<{ Kind::Machine }>>>>,
    pub major: Option<NonZero<u16>>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[schemars(with = "BTreeMap<NonZero<u16>, String>")]
    pub bridge: BTreeMap<NonZero<u16>, String>,
    pub proxy: Option<Name>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[schemars(with = "BTreeMap<NonZero<u16>, Probe>")]
    pub ready: BTreeMap<NonZero<u16>, Probe>,
    pub roles: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl Service {
    fn new<H: Clone>(instance: &Instance<H>, is_local: bool, proxy: Option<&Name>) -> Self
    where for<'server> Hosting<BTreeSet<Id<{ Kind::Machine }>>>: From<&'server H> {
        let hosting = Hosting::from(&instance.hosting);
        let (name, engine) = (instance.name(), hosting.engine());
        let proxied = interface(instance.category).is_proxied;
        let pooler = (engine == Some(ServiceEngine::Postgres)).then(|| (POOLER_PORT, ServiceRole::Pooler.alias(name)));
        let listening = engine.and_then(ServiceEngine::port).into_iter().map(|port| (port, name.to_string()));
        let bridge = listening.chain(pooler).filter(|_| is_local && !proxied).collect();
        let roles = instance.shares.iter().filter(|_| engine == Some(ServiceEngine::Postgres)).map(|share| (share.native_name.clone(), roles(share))).collect();
        let major = hosting.major();
        Self { instance: Instance { hosting, ..instance.clone() }, major, bridge, proxy: proxy.filter(|_| proxied).cloned(), ready: engine.map_or_else(BTreeMap::new, readiness), roles }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn roles(share: &Share) -> BTreeMap<String, Vec<String>> {
    let name = &share.native_name;
    let mut relays = queues::roles(share);
    let migrator = share.structure().map(|_| engine_role(name, EngineRole::Migrator));
    let roles = [
        ("writer", vec![name.clone()]),
        ("reader", vec![engine_role(name, EngineRole::Reader)]),
        ("migration", migrator.into_iter().collect()),
        ("mover", relays.next().into_iter().collect()),
        ("senders", relays.collect()),
    ];
    roles.into_iter().filter(|(_, roles)| !roles.is_empty()).map(|(purpose, roles)| (purpose.to_owned(), roles)).collect()
}
