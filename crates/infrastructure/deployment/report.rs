use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use oci_spec::image::Digest;
use serde::{Serialize, Serializer};
use serde_json::Value;
use serde_with::{DisplayFromStr, SerializeAs, serde_as};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Ready, Supervision};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::{Backups, Environment};
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::route::Addressed;
use zirbana_docker::projects::Observation;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface, major, ports};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::network::Routes;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::resources::{Resources, Run, runs};
use zirbana_placement::scheduling::Choice;
use zirbana_placement::selection::Selection;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_postgres::installation::POOLER;
use zirbana_provisioning::graph::Graph;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Restart, Start};
use zirbana_state::records::Fingerprint;

use self::local::observed;
use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::{Builds, Planned};
use crate::continuity::Coverage;
use crate::disclosure::{Kept, Withheld};
use crate::inventory::Inventory;
use crate::services::postgres::queues;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::readiness;

// --- [MODULES] -------------------------------------------------------------------------

mod display;
pub mod local;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ErrorReport;

impl<E: Error> SerializeAs<E> for ErrorReport {
    fn serialize_as<S: Serializer>(error: &E, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
}

pub(crate) struct Outcome;

impl<T: Serialize, E: Error> SerializeAs<Result<T, E>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> { zirbana_machine::facts::outcome(outcome, serializer) }
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub backend: Name,
    #[serde(skip)]
    pub executable: Option<Kept<Box<crate::plan::Executable>>>,
    pub environment: Name,
    #[serde(skip)]
    pub graph: Option<Kept<Graph<Address, Value>>>,
    pub changes: Option<Withheld<Graph<Address, Value>>>,
    pub applications: BTreeMap<Name, Application>,
    pub instances: BTreeMap<Name, Service>,
    pub containers: Vec<Withheld<Container<Lifecycle<NonZero<u16>>, Option<Id<{ Kind::Machine }>>>>>,
    pub daemons: Vec<Withheld<Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana_service_manager::supervision::Scope, Option<Id<{ Kind::Machine }>>>>>,
    #[serde(flatten)]
    pub scope: Scope,
}

#[serde_as]
#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename_all = "lowercase")]
pub enum Scope {
    Local {
        exec: BTreeMap<Name, Vec<Name>>,
        observed: Option<BTreeMap<String, ObservedContainer>>,
        #[serde_as(as = "Vec<ErrorReport>")]
        #[serde(skip_serializing_if = "Vec::is_empty")]
        failures: Vec<DeploymentError>,
    },
    Named {
        #[serde(skip_serializing_if = "Selection::is_empty")]
        selection: Selection,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        choices: BTreeMap<Address, Choice>,
        basis: Option<Fingerprint>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        schemas: Vec<Schema>,
        ingress: Option<Box<Withheld<zirbana::route::Ingress>>>,
        #[serde(rename = "privatePaths")]
        private_paths: Routes,
        #[serde(flatten)]
        archiving: Option<Box<Archiving>>,
        routes: Vec<Addressed>,
        #[serde_as(as = "Vec<DisplayFromStr>")]
        images: Vec<Withheld<PinnedImage>>,
        #[serde(flatten)]
        inventory: Box<Inventory>,
    },
}

#[derive(Debug, Serialize)]
pub struct Archiving {
    pub backup: Withheld<Backups>,
    #[serde(rename = "backupCoverage")]
    pub coverage: Coverage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub instance: Name,
    pub owner: Address,
    pub digest: String,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Application {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<Digest>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Withheld<PinnedImage>>,
    pub access: Option<&'static str>,
    pub resources: BTreeMap<String, Resource>,
    pub settings: BTreeMap<VariableName, SettingSource>,
    pub processes: BTreeMap<Name, Process>,
}

#[derive(Debug, Serialize)]
pub struct Resource {
    pub category: ServiceKind,
    pub role: Option<String>,
    pub variables: Vec<VariableName>,
    #[serde(flatten)]
    pub supplier: Supplier,
}

#[serde_as]
#[derive(Debug, Serialize, derive_more::Display)]
#[serde(untagged)]
pub enum Supplier {
    #[display("on {instance}")]
    Service { instance: Name, owner: Address },
    #[display("from {process}")]
    Process { process: ProcessReference },
    #[display("unresolved ({unresolved})")]
    Unresolved {
        #[serde_as(as = "ErrorReport")]
        unresolved: PlanError,
    },
}

#[derive(Debug, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum SettingSource {
    Input(VariableName),
    #[display("environment")]
    Environment,
    #[display("declaration")]
    Declaration,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Process {
    #[serde(flatten)]
    pub run: Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>,
    #[serde_as(as = "Option<ErrorReport>")]
    pub unavailable: Option<PlanError>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedContainer {
    pub status: Option<ContainerStateStatusEnum>,
    pub health: Option<HealthStatusEnum>,
    pub exit_code: Option<i64>,
    pub ports: BTreeMap<String, Vec<core::net::SocketAddr>>,
}

#[derive(Debug, Serialize)]
pub struct Service {
    #[serde(flatten)]
    pub instance: Instance<InstancePlacement<Option<Id<{ Kind::Machine }>>>>,
    pub bridge: BTreeMap<NonZero<u16>, String>,
    pub proxy: Option<Name>,
    pub ready: BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>,
    pub roles: BTreeMap<String, BTreeMap<&'static str, Vec<String>>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Plan {
    #[must_use]
    pub const fn inventory(&self) -> Option<&Inventory> {
        match &self.scope {
            Scope::Named { inventory, .. } => Some(inventory),
            Scope::Local { .. } => None,
        }
    }

    #[must_use]
    pub fn is_partial(&self) -> bool {
        let withheld = match &self.scope {
            Scope::Local { failures, .. } => !failures.is_empty() || self.changes.iter().flat_map(|changes| changes.iter()).any(|change| change.work.get(local::BLOCKED).is_some()),
            Scope::Named { inventory, .. } => inventory.is_partial(),
        };
        withheld || self.backup_unavailable() || self.unconnected().next().is_some()
    }

    pub(crate) fn backup_unavailable(&self) -> bool {
        matches!(&self.scope, Scope::Named { archiving: Some(archiving), .. } if archiving.backup.schedule.is_some() && archiving.coverage.databases.is_empty())
    }

    fn unconnected(&self) -> impl Iterator<Item = &PlanError> {
        self.applications.values().flat_map(|app| {
            let needs = app.resources.values().filter_map(|need| if let Supplier::Unresolved { unresolved } = &need.supplier { Some(unresolved) } else { None });
            needs.chain(app.processes.values().filter_map(|process| process.unavailable.as_ref()))
        })
    }

    pub(crate) fn record_inputs(&mut self, state: Option<Fingerprint>, builds: &Builds<'_>, definitions: &SchemaInputs) {
        if let Scope::Named { basis, schemas, .. } = &mut self.scope {
            *basis = state;
            *schemas = definitions.digests().collect();
        }
        for (app, report) in &mut self.applications {
            let planned = builds.planned.get(app).and_then(Option::as_ref);
            let restored = builds.restored.get(app).and_then(|(_, images)| images.values().next());
            report.capture = planned.map(|planned| planned.capture.clone());
            report.image = planned.and_then(Planned::image).or(restored).cloned().map(Withheld::from);
        }
    }

    pub(crate) fn propose(&mut self, selected: Selection, proposed: Graph<Address, Value>) {
        if let Scope::Named { selection, .. } = &mut self.scope {
            *selection = selected;
        }
        (self.changes, self.graph) = (Some(proposed.clone().into()), Some(Kept(proposed)));
    }

    pub(crate) fn unresolved(mut self, unread: Vec<DeploymentError>) -> Self {
        if let Scope::Local { failures, .. } = &mut self.scope {
            *failures = unread;
        }
        self
    }

    pub fn local(document: &Document, resources: &Resources, changes: Graph<Address, Value>, seen: Option<&Observation>) -> Self {
        let runs = runs(&document.apps).map(|run| Run { on: BTreeMap::new(), ..run });
        let dependencies = resources.dependencies(document);
        let needed = |app: &App| {
            let needed = dependencies.needed(&app.id);
            resources.instances.iter().filter(|instance| needed.contains(&instance.address())).map(Instance::name).cloned().collect()
        };
        let exec = document.apps.iter().map(|app| (app.id.name().clone(), needed(app))).collect();
        let scope = Scope::Local { exec, observed: seen.map(observed), failures: Vec::new() };
        let placed = |&engine: &_| InstancePlacement { hosting: Hosting::run_by(engine, None), major: None };
        Self { graph: Some(Kept(changes.clone())), changes: Some(changes.into()), ..Self::new((document, None), resources, runs, |()| None, placed, scope) }
    }

    #[must_use]
    pub fn named<'image>(document: &Document, environment: &Environment, placement: &Placement, images: impl IntoIterator<Item = &'image PinnedImage>, inventory: Inventory) -> Self {
        let runs = placement.processes.iter().map(|run| Run { on: run.on.iter().map(|(machine, &copies)| (machine.clone(), copies)).collect(), ..run.clone() });
        let decided = (placement.choices.clone(), placement.paths.clone());
        Self::project((document, environment), (&placement.resources, &placement.routes), runs, decided, images, inventory, |on| Some(on.clone()))
    }

    pub(crate) fn unplaced<'image>(document: &Document, environment: &Environment, intent: &Intent, images: impl IntoIterator<Item = &'image PinnedImage>, inventory: Inventory) -> Self {
        let runs = intent.processes.iter().map(|run| Run { on: BTreeMap::new(), ..run.clone() });
        Self::project((document, environment), (&intent.resources, &intent.routes), runs, <_>::default(), images, inventory, |_| None)
    }

    fn project<'image, M: Clone>(
        (document, environment): (&Document, &Environment),
        (resources, routes): (&Resources<M, InstancePlacement<M>>, &[Addressed]),
        runs: impl IntoIterator<Item = Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>,
        (choices, paths): (BTreeMap<Address, Choice>, Routes),
        images: impl IntoIterator<Item = &'image PinnedImage>,
        mut inventory: Inventory,
        machine: impl Fn(&M) -> Option<Id<{ Kind::Machine }>>,
    ) -> Self {
        let closed = "SSH is closed to the declared `operators`, so machines behind it were not read. `apply` opens it first and plans the rest then";
        inventory.notes.extend(inventory.excludes_operators().then(|| closed.to_owned()));
        let scope = Scope::Named {
            selection: Selection::default(),
            choices,
            routes: routes.to_vec(),
            images: images.into_iter().cloned().sorted_unstable_by(|left, right| left.reference.cmp(&right.reference)).map(Withheld::from).collect(),
            inventory: Box::new(inventory),
            ingress: environment.ingress.clone().map(|ingress| Box::new(ingress.into())),
            private_paths: paths,
            basis: None,
            schemas: Vec::new(),
            archiving: environment.backup.clone().map(|backups| Box::new(Archiving { backup: backups.into(), coverage: Coverage::of(&resources.instances) })),
        };
        let placed = |InstancePlacement { hosting, major }: &_| {
            let hosting = match hosting {
                Hosting::Machine { engine, on } => Hosting::Machine { engine: *engine, on: machine(on) },
                Hosting::Provider(offering) => Hosting::Provider(offering.clone()),
                Hosting::Unserved(engine) => Hosting::Unserved(*engine),
            };
            InstancePlacement { hosting, major: *major }
        };
        Self::new((document, Some(environment)), resources, runs, &machine, placed, scope)
    }

    fn new<M: Clone, P: Clone>(
        (document, environment): (&Document, Option<&Environment>),
        resources: &Resources<M, P>,
        runs: impl IntoIterator<Item = Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>,
        machine: impl Fn(&M) -> Option<Id<{ Kind::Machine }>>,
        placed: impl Fn(&P) -> InstancePlacement<Option<Id<{ Kind::Machine }>>>,
        scope: Scope,
    ) -> Self {
        let bindings = Bindings::new(&resources.instances);
        let mut runs = grouped::<_, _, Vec<_>>(runs.into_iter().map(|run| (run.process.app.clone(), [run])));
        let applications = document.apps.iter().filter_map(|app| Some((app.id.name().clone(), application(app, runs.remove(&app.id)?, &bindings, environment)))).collect();
        let proxy = resources.instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).filter(|_| environment.is_none()).map(Instance::name);
        let instances = resources.instances.iter().map(|instance| (instance.name().clone(), service(instance, placed(&instance.placed), environment.is_none(), proxy)));
        let containers = resources.containers.iter().map(|container| Container { on: machine(&container.on), ..container.clone() }.into());
        let daemons = resources.daemons.iter().map(|daemon| Daemon { on: machine(&daemon.on), ..daemon.clone() }.into());
        Self {
            backend: document.backend.clone(),
            executable: None,
            environment: environment.map_or_else(|| zirbana::literal!(Name, zirbana::reference::LOCAL), |environment| environment.id.name().clone()),
            graph: None,
            changes: None,
            applications,
            instances: instances.collect(),
            containers: containers.collect(),
            daemons: daemons.collect(),
            scope,
        }
    }
}

fn application<P>(app: &App, runs: Vec<Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>, bindings: &Bindings<'_, P>, environment: Option<&Environment>) -> Application {
    let (source, access) = match &app.source {
        Source::Files(files) => (format!("files at {}", files.folder.display()), "loopback"),
        Source::Base(base) => (format!("build at {}", base.folder().display()), "bridge"),
        Source::Image(image) => (image.reference.to_string(), "bridge"),
    };
    let resources = app.connections().map(|(key, need)| {
        let supplier = match bindings.get(app, key) {
            Ok(Some(Binding::Service(binding))) => Supplier::Service { instance: binding.instance.name().clone(), owner: binding.share.owner.clone() },
            Ok(Some(Binding::Process(process))) => Supplier::Process { process: process.clone() },
            Ok(None) => return None,
            Err(unresolved) => Supplier::Unresolved { unresolved },
        };
        Some((key.to_string(), Resource { category: need.kind, role: need.interface.role().map(str::to_owned), variables: need.fields.into_iter().map(|field| field.variable).collect(), supplier }))
    });
    let overrides = environment.and_then(|environment| environment.overrides.iter().find(|stated| stated.app == app.id));
    let settings = app.settings.iter().map(|(key, setting)| {
        let origin = match setting {
            zirbana::app::Setting::Secret {} => SettingSource::Input(app_variable(&app.id, key)),
            zirbana::app::Setting::Plain(_) if overrides.is_some_and(|stated| stated.settings.contains_key(key)) => SettingSource::Environment,
            zirbana::app::Setting::Plain(_) => SettingSource::Declaration,
        };
        (VariableName::from(key), origin)
    });
    let processes = runs.into_iter().map(|run| {
        let (entry, unavailable) = run.command(&app.source).map_or_else(|error| (None, Some(error)), |entry| (entry, None));
        (run.process.process.clone(), Process { run: Run { entry, ..run }, unavailable })
    });
    Application {
        source,
        capture: None,
        image: None,
        access: environment.is_none().then_some(access),
        resources: resources.flatten().collect(),
        settings: settings.collect(),
        processes: processes.collect(),
    }
}

fn service<P: Clone>(instance: &Instance<P>, placed: InstancePlacement<Option<Id<{ Kind::Machine }>>>, local: bool, proxy: Option<&Name>) -> Service {
    let (name, engine) = (instance.name(), placed.engine());
    let proxied = interface(instance.category).routing == Routing::Proxied;
    let hosts = [name.to_string(), format!("{name}-{POOLER}")];
    let bridge = engine.filter(|_| local && !proxied).into_iter().flat_map(ports).copied().zip(hosts).collect();
    let roles = instance.shares.iter().filter(|_| engine == Some(ServiceEngine::Postgres)).map(|share| (share.native_name.clone(), roles(share))).collect();
    let major = placed.major.or_else(|| engine.map(major));
    Service {
        instance: Instance { placed: InstancePlacement { major, ..placed }, ..instance.clone() },
        bridge,
        proxy: proxy.filter(|_| proxied).cloned(),
        ready: engine.map_or_else(BTreeMap::new, readiness),
        roles,
    }
}

fn roles(share: &Share) -> BTreeMap<&'static str, Vec<String>> {
    let name = &share.native_name;
    let mut relays = queues::roles(share);
    let migrator = matches!(share.kind, ShareKind::Database { structure: Some(_), .. }).then(|| engine_role(name, EngineRole::Migrator));
    let single = [("writer", Some(name.clone())), ("reader", Some(engine_role(name, EngineRole::Reader))), ("migration", migrator), ("mover", relays.next())];
    single.map(|(purpose, role)| (purpose, role.into_iter().collect())).into_iter().chain([("senders", relays.collect::<Vec<_>>())]).filter(|(_, roles)| !roles.is_empty()).collect()
}
