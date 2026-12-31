use core::iter;
use core::mem::take;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::backups::Backups;
use zirbana::daemon::{Daemon, Supervision};
use zirbana::errors::{Site, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::literal;
use zirbana::names::{Name, VariableName};
use zirbana::overrides::{DataOwner, ExternalEndpoint, SchemaAuthority};
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, LOCAL, ProcessReference, Producer, RecordedAddress, Rewrite, Segment};
use zirbana::route::{Addressed, Ingress};
use zirbana::values::View;
use zirbana::volume::Storage;
use zirbana::{app::source::Source, container::Container};
use zirbana_build::Sources;
use zirbana_placement::candidates::{Located, Stage};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::placement::Intent;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::resources::{Resources, Run};
use zirbana_placement::scheduling::Choice;
use zirbana_placement::selection::Selection;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::{Graph, Reason, Wait};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_state::records::Fingerprint;

use crate::application::artifacts::{Artifact, ImagePlan, Supply};
use crate::continuity::Coverage;
use crate::definition::disclosure::{Disclosable, Kept, Withheld};
use crate::errors::Recovery;
use crate::grants::imports::ImportReport;
use crate::host::ownership::ServiceRole;
use crate::plan::inventory::{Inventory, Unresolved};
use crate::plan::notes::Note;
use crate::plan::rollouts::Rollout;
use crate::plan::values::Inputs;
use crate::services::postgres::queues;
use crate::services::readiness;
use crate::state::release::Schema;
use crate::state::work::steps::StepKind;
use crate::state::work::{Disclosed, Infrastructure};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod display;
pub mod local;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Plan {
    pub backend: Name,
    pub environment: Name,
    pub changes: Option<Graph<Disclosed>> = None,
    #[serde(skip)]
    pub graph: Option<Kept<Graph<Infrastructure>>> = None,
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
    pub volumes: Vec<Volume>,
    pub containers: Vec<Placed<Container<Lifecycle<NonZero<u16>>>>>,
    pub daemons: Vec<Placed<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>>,
    pub basis: Option<Fingerprint> = None,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<Schema> = Vec::new(),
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

#[derive(Debug, thiserror::Error)]
#[error("the plan for `{}` has unresolved parts{}", _0.environment, _0.unresolved().format_with("", |unresolved, out| out(&format_args!("\n{unresolved}"))))]
pub struct PartialPlan(pub Box<Plan>);

impl From<PartialPlan> for DeploymentError {
    fn from(partial: PartialPlan) -> Self {
        let plan = &partial.0;
        let within = Some(&plan.environment).filter(|environment| environment.as_ref() != LOCAL);
        let next = within.and_then(|_| plan.failures().find_map(|failure| failure.advice_within(within)));
        let diagnostics = plan.failures().flat_map(Self::diagnostics).collect();
        let class = plan.unresolved().map(|unresolved| unresolved.class).min().unwrap_or(FailureClass::Refused);
        Self::raised(Recovery { class, next: next.map(Into::into), diagnostics }, partial)
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Volume {
    pub id: Id<{ Kind::Volume }>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub on: BTreeSet<ComputeTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<Storage>,
}

#[derive(Debug, Serialize, Deserialize, derive_more::Deref, schemars::JsonSchema)]
#[serde(bound(deserialize = "T: Rewrite + Disclosable + Deserialize<'de>"))]
#[schemars(rename = "Placed_{T}")]
pub struct Placed<T> {
    #[deref(forward)]
    #[serde(flatten)]
    pub declared: Withheld<T>,
    pub on: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Archiving {
    pub backup: Withheld<Backups>,
    #[serde(rename = "backupCoverage")]
    pub coverage: Coverage,
}

impl Archiving {
    fn lacks_data(&self) -> bool { self.backup.schedule.is_some() && self.coverage.archived.is_empty() }
}

impl Plan {
    pub fn new<On: Stage>(view: View<'_>, intent: &Intent<On>) -> Self
    where for<'server> Hosting<BTreeSet<Id<{ Kind::Machine }>>>: From<&'server On::Server> {
        let (Resources { containers, daemons, instances, volumes }, is_local) = (&intent.resources, view.environment.is_none());
        let on = |placed: &dyn Located| placed.places().occupied();
        let machine = |placed: &dyn Located| on(placed).into_keys().find_map(ComputeTarget::try_as_machine);
        let runs = intent.processes.iter().map(|run| {
            let copies = on(&run.on).into_iter().filter_map(|(target, copies)| Some((target.try_as_machine()?, NonZero::new(copies)?)));
            (run.process.app.clone(), [Run { on: copies.collect(), ..run.clone() }])
        });
        let (bindings, mut runs) = (Bindings::new(instances), grouped::<_, _, Vec<_>>(runs));
        let applications = view.document.apps.iter().filter_map(|app| Some((app.id.name().clone(), Application::new(view, app, runs.remove(&app.id)?, &bindings))));
        let started = |app: &App| {
            let needed = intent.dependencies.command_resources(app);
            instances.iter().filter(|instance| needed.contains(&instance.address())).map(Instance::name).cloned().collect()
        };
        let proxy = instances.iter().find(|instance| is_local && instance.category == ServiceKind::ReverseProxy).map(Instance::name);
        Self {
            backend: view.document.backend.clone(),
            environment: view.environment.map_or_else(|| literal!(Name, LOCAL), |environment| environment.id.name().clone()),
            exec: view.document.apps.iter().filter(|_| is_local).map(|app| (app.id.name().clone(), started(app))).collect(),
            applications: applications.collect(),
            instances: instances.iter().map(|instance| (instance.name().clone(), Service::new(instance, is_local, proxy))).collect(),
            volumes: volumes.iter().map(|volume| Volume { id: volume.id.clone(), on: on(&volume.on).into_keys().collect(), storage: volume.storage.clone() }).collect(),
            containers: containers.iter().map(|container| Placed { declared: Container { on: (), ..container.clone() }.into(), on: machine(&container.on) }).collect(),
            daemons: daemons.iter().map(|daemon| Placed { declared: Daemon { on: (), ..daemon.clone() }.into(), on: machine(&daemon.on) }).collect(),
            ingress: view.environment.and_then(|environment| environment.ingress.clone()).map(|ingress| Box::new(ingress.into())),
            routes: intent.routes.clone(),
            inventory: Box::default(),
            ..
        }
    }

    // --- [FAILURES]

    pub(crate) fn failures(&self) -> impl Iterator<Item = &DeploymentError> { self.inventory.unscheduled.iter().chain(&self.inventory.failures) }

    pub(crate) fn map_failures(&mut self, map: impl Fn(DeploymentError, &Name) -> DeploymentError) {
        let apply = |failure| map(failure, &self.environment);
        let Inventory { unscheduled, failures, .. } = &mut *self.inventory;
        *unscheduled = unscheduled.take().map(apply);
        *failures = take(failures).into_iter().map(apply).collect();
    }

    pub fn is_partial(&self) -> bool { self.unresolved().next().is_some() }

    pub fn unresolved(&self) -> impl Iterator<Item = Unresolved> {
        let unconnected = self.selected_apps().flat_map(|(_, app)| {
            let needs = app.resources.values().filter_map(|need| if let Supplier::Unresolved { unresolved } = &need.supplier { Some((need.address.clone(), unresolved)) } else { None });
            needs.chain(app.processes.values().filter_map(|process| Some((Address::from(&process.run.process), process.unavailable.as_ref()?))))
        });
        let unconnected =
            unconnected.flat_map(|(needing, failure)| Unresolved::of(failure).into_iter().map(move |cause| Unresolved { at: cause.at.or_else(|| Some(needing.clone().into())), ..cause }));
        let archives = self.lacks_archives().then(|| Unresolved {
            at: Some(Site::from(Segment::Environment(self.environment.clone())).key("backup")),
            class: FailureClass::Refused,
            reason: "a schedule needs durable data on a machine of this environment".to_owned(),
        });
        self.inventory.unresolved().chain(unconnected).chain(archives)
    }

    pub(crate) fn resolved(self) -> Result<Self, DeploymentError> { if self.is_partial() { Err(PartialPlan(Box::new(self)).into()) } else { Ok(self) } }

    pub(crate) fn lacks_archives(&self) -> bool { self.archiving.as_deref().is_some_and(Archiving::lacks_data) }

    // --- [CHANGES]

    fn selected_apps(&self) -> impl Iterator<Item = (&Name, &Application)> {
        self.applications.iter().filter(|(app, _)| self.selection.is_empty() || self.selection.includes(&Segment::App((*app).clone()).into()))
    }

    fn described(&self) -> impl Iterator<Item = (&Address, &[Id<{ Kind::App }>])> {
        let changed = self.changes.iter().flat_map(Graph::changes).filter(|change| matches!(&change.reason, Reason::Declared(fields) if fields.contains("api")));
        let described = changed.filter_map(|change| {
            let Some(StepKind::Process(app, process)) = StepKind::of(&change.address) else { return None };
            Some((&change.address, self.applications.get(app)?.processes.get(process)?.callers.as_slice()))
        });
        described.filter(|(_, callers)| !callers.is_empty())
    }

    pub(crate) fn joining_builders(&self) -> impl Iterator<Item = &Address> {
        let meshed = self.inventory.notes.iter().filter(|_| self.inventory.mesh.is_some());
        meshed.filter_map(|note| if let Note::OrderedBuilder { pool, .. } = note { Some(pool) } else { None })
    }
}

// --- [WORKLOADS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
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

impl From<&Artifact> for AppImage {
    fn from(artifact: &Artifact) -> Self {
        match &artifact.image {
            ImagePlan::Build { sources: Err(waits_for), .. } | ImagePlan::Open { waits_for, .. } => Self::Open { reason: waits_for.to_string() },
            ImagePlan::Build { capture, sources: Ok(sources), former, choice } => {
                let former = former.iter().flat_map(Sources::iter).collect::<BTreeMap<_, _>>();
                let sources = sources.iter().map(|(input, pin)| {
                    let former = former.get(input).filter(|former| **former != pin).map(ToString::to_string);
                    (input.to_owned(), BuildSource { pin: pin.to_string(), former })
                });
                Self::Build { capture: capture.digest().to_string(), sources: sources.collect(), builders: choice.builders.clone() }
            }
            ImagePlan::Copy(from, _) => Self::Copy { from: from.to_string() },
            ImagePlan::Finished(image, _) => Self::Image { image: image.to_string() },
            ImagePlan::Supplied(_) => Self::Transfer { images: artifact.supplies.iter().map(|(machine, supply)| (machine.clone(), supply.into())).collect() },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BuildSource {
    pub pin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MachineImage {
    pub image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Name>,
}

impl From<&Supply> for MachineImage {
    fn from(supply: &Supply) -> Self { Self { image: supply.image.to_string(), from: supply.holder.as_ref().map(|holder| holder.machine.clone()) } }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Application {
    pub source: String,
    pub access: Option<String>,
    pub resources: BTreeMap<String, Resource>,
    pub processes: BTreeMap<Name, Process>,
}

impl Application {
    fn new<'definition, P>(view: View<'definition>, app: &'definition App, runs: Vec<Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>, bindings: &Bindings<'definition, P>) -> Self {
        let (source, access) = match &app.source {
            Source::Files(files) => (format!("files at {}", files.folder.display()), "loopback"),
            Source::Base(base) => (format!("build at {}", base.folder().display()), "bridge"),
            Source::Dockerfile(source) => (format!("Dockerfile at {}", source.path.display()), "bridge"),
            Source::Image(image) => (image.reference.to_string(), "bridge"),
        };
        let resources = bindings.resolve(view, app).filter_map(|(key, need, binding)| {
            let supplier = match binding {
                Ok(Binding::Service(binding)) => Supplier::Service { instance: binding.instance.name().clone(), owner: binding.share.owner.clone() },
                Ok(Binding::Process(process)) => Supplier::Process { process: process.clone() },
                Ok(Binding::Endpoint(ExternalEndpoint { owner, account, schema, .. })) => Supplier::Endpoint { owner: owner.clone(), account: account.clone(), schema: *schema },
                Ok(Binding::Granted(contract)) => Supplier::Granted { contract: contract.clone() },
                Err(unresolved) => Supplier::Unresolved { unresolved: unresolved.into() },
            };
            let variables = need.fields.into_iter().map(|field| field.variable).collect();
            Some((key.to_string(), Resource { address: app.address(key)?, category: need.kind, role: need.interface.role().map(str::to_owned), variables, supplier }))
        });
        let processes = runs.into_iter().map(|run| {
            let (entry, unavailable) = run.command(&app.source).map_or_else(|error| (None, Some(error.into())), |entry| (entry, None));
            let callers = view.document.callers(&run.process).map(|app| app.id.clone()).collect();
            (run.process.process.clone(), Process { run: Run { entry, ..run }, callers, unavailable })
        });
        Self { source, access: view.environment.is_none().then(|| access.to_owned()), resources: resources.collect(), processes: processes.collect() }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Process {
    #[serde(flatten)]
    pub run: Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<Id<{ Kind::App }>>,
    pub unavailable: Option<DeploymentError>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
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
    #[schemars(with = "BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>")]
    pub ready: BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>,
    pub roles: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

impl Service {
    fn new<H: Clone>(instance: &Instance<H>, is_local: bool, proxy: Option<&Name>) -> Self
    where for<'server> Hosting<BTreeSet<Id<{ Kind::Machine }>>>: From<&'server H> {
        let hosting = Hosting::from(&instance.hosting);
        let (name, engine) = (instance.name(), hosting.engine());
        let proxied = interface(instance.category).is_proxied;
        let bridge = engine.filter(|_| is_local && !proxied).into_iter().flat_map(|engine| iter::zip(engine.ports(), ServiceRole::of(engine))).map(|(&port, role)| (port, role.alias(name))).collect();
        let roles = instance.shares.iter().filter(|_| engine == Some(ServiceEngine::Postgres)).map(|share| (share.native_name.clone(), roles(share))).collect();
        let major = hosting.major();
        Self { instance: Instance { hosting, ..instance.clone() }, major, bridge, proxy: proxy.filter(|_| proxied).cloned(), ready: engine.map_or_else(BTreeMap::new, readiness), roles }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn roles(share: &Share) -> BTreeMap<String, Vec<String>> {
    let name = &share.native_name;
    let mut relays = queues::roles(share);
    let migrator = matches!(share.kind, ShareKind::Database { structure: Some(_), .. }).then(|| engine_role(name, EngineRole::Migrator));
    let roles = [
        ("writer", vec![name.clone()]),
        ("reader", vec![engine_role(name, EngineRole::Reader)]),
        ("migration", migrator.into_iter().collect()),
        ("mover", relays.next().into_iter().collect()),
        ("senders", relays.collect()),
    ];
    roles.into_iter().filter(|(_, roles)| !roles.is_empty()).map(|(purpose, roles)| (purpose.to_owned(), roles)).collect()
}
