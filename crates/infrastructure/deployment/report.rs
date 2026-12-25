use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use oci_spec::image::Digest;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::Value;
use serde_with::{DisplayFromStr, SerializeAs, serde_as};
use zirbana::app::App;
use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::{Backups, Environment, Scheduling};
use zirbana::route::Addressed;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::projects::Observation;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface, major, ports};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::placement::{Candidates, Placement};
use zirbana_placement::postgres::{EngineRole, POOLER, engine_role};
use zirbana_placement::resources::{Resources, Run};
use zirbana_placement::scheduling::Choice;
use zirbana_placement::selection::Selection;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::Graph;
use zirbana_registry::PinnedImage;
use zirbana_state::records::Fingerprint;

use self::local::observed;
use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::image::Builds;
use crate::continuity::Coverage;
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
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> {
        match outcome {
            Ok(value) => value.serialize(serializer),
            Err(error) => {
                let mut failure = serializer.serialize_map(Some(1))?;
                failure.serialize_entry("error", &format_args!("{}", Report::new(error)))?;
                failure.end()
            }
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub backend: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<Box<crate::plan::Executable>>,
    pub environment: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Graph<Address, Value>>,
    pub applications: BTreeMap<Name, Application>,
    pub instances: BTreeMap<Name, Service>,
    pub containers: Vec<Container<Supervision<Start, Restart, NonZero<u16>>, Option<Id<{ Kind::Machine }>>>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope, Option<Id<{ Kind::Machine }>>>>,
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
        scheduling: Scheduling,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        choices: BTreeMap<Address, Choice>,
        basis: Option<Fingerprint>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        schemas: Vec<Schema>,
        ingress: Option<Box<zirbana::route::Ingress>>,
        #[serde(rename = "privatePaths")]
        private_paths: Box<zirbana_placement::network::Routes>,
        #[serde(skip_serializing_if = "Option::is_none")]
        backup: Option<Box<Backups>>,
        #[serde(rename = "backupCoverage", skip_serializing_if = "Option::is_none")]
        backup_coverage: Option<Coverage>,
        routes: Vec<Addressed>,
        #[serde_as(as = "Vec<DisplayFromStr>")]
        images: Vec<PinnedImage>,
        #[serde(flatten)]
        inventory: Box<Inventory>,
    },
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
    pub image: Option<PinnedImage>,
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
    pub fn assets(&self) -> &[(Address, Option<zirbana_accounts::Observation<crate::accounts::AssetDetails>>)] { self.inventory().map_or(&[], |inventory| &inventory.assets) }

    #[must_use]
    pub fn partial(&self) -> bool {
        let withheld = match &self.scope {
            Scope::Local { failures, .. } => !failures.is_empty() || self.changes.iter().flat_map(|changes| changes.iter()).any(|change| change.work.get(local::BLOCKED).is_some()),
            Scope::Named { inventory, .. } => inventory.partial(),
        };
        let unconnected =
            |app: &Application| app.resources.values().any(|need| matches!(need.supplier, Supplier::Unresolved { .. })) || app.processes.values().any(|process| process.unavailable.is_some());
        withheld || self.backup_unavailable() || self.applications.values().any(unconnected)
    }

    pub(crate) fn backup_unavailable(&self) -> bool {
        matches!(&self.scope, Scope::Named { backup: Some(backups), backup_coverage: held, .. } if backups.schedule.is_some() && held.as_ref().is_none_or(|coverage| coverage.databases.is_empty()))
    }

    pub(crate) fn record_inputs(&mut self, state: Option<Fingerprint>, builds: &Builds<'_>, definitions: &SchemaInputs) {
        if let Scope::Named { basis, schemas, .. } = &mut self.scope {
            *basis = state;
            *schemas = definitions.digests().collect();
        }
        for (app, (_, images)) in &builds.restored {
            self.applications.get_mut(app).into_iter().for_each(|report| report.image = images.values().next().cloned().or_else(|| report.image.take()));
        }
        for (app, planned) in &builds.planned {
            let Some((report, planned)) = self.applications.get_mut(app).zip(planned.as_ref()) else { continue };
            (report.capture, report.image) = (Some(planned.capture.clone()), planned.image().cloned());
        }
    }

    pub(crate) fn schemas(&self) -> &[Schema] { if let Scope::Named { schemas, .. } = &self.scope { schemas } else { &[] } }

    pub(crate) fn propose(&mut self, selected: Selection, proposed: Graph<Address, Value>) {
        if let Scope::Named { selection, .. } = &mut self.scope {
            *selection = selected;
        }
        self.changes = Some(proposed);
    }

    pub(crate) fn unresolved(mut self, unread: Vec<DeploymentError>) -> Self {
        if let Scope::Local { failures, .. } = &mut self.scope {
            *failures = unread;
        }
        self
    }

    pub fn local(document: &Document, resources: &Resources, changes: Graph<Address, Value>, seen: Option<&Observation>) -> Result<Self, PlanError> {
        let runs = local::runs(document)?.into_iter().map(|run| Run { on: BTreeMap::new(), ..run });
        let dependencies = resources.dependencies(document);
        let needed = |app: &App| {
            let needed = dependencies.needed(&app.id);
            resources.instances.iter().filter(|instance| needed.contains(&instance.address())).map(Instance::name).cloned().collect()
        };
        let exec = document.apps.iter().map(|app| (app.id.name().clone(), needed(app))).collect();
        let scope = Scope::Local { exec, observed: seen.map(observed), failures: Vec::new() };
        let placed = |&engine: &_| InstancePlacement { hosting: Hosting::Machine { engine, on: None }, major: None };
        Ok(Self { changes: Some(changes), ..Self::new((document, None), resources, runs, |()| None, placed, scope) })
    }

    #[must_use]
    pub fn named<'image>(document: &Document, environment: &Environment, placement: &Placement, images: impl IntoIterator<Item = &'image PinnedImage>, inventory: Inventory) -> Self {
        Self::project(document, environment, placement, images, inventory, |on| Some(on.clone()), |on| on.iter().map(|(machine, &copies)| (machine.clone(), copies)).collect())
    }

    pub(crate) fn unplaced<'image>(
        document: &Document,
        environment: &Environment,
        placement: &Placement<Candidates, Candidates>,
        images: impl IntoIterator<Item = &'image PinnedImage>,
        inventory: Inventory,
    ) -> Self {
        Self::project(document, environment, placement, images, inventory, |_| None, |_| BTreeMap::new())
    }

    fn project<'image, M: Clone, P: Clone>(
        document: &Document,
        environment: &Environment,
        placement: &Placement<M, P>,
        images: impl IntoIterator<Item = &'image PinnedImage>,
        inventory: Inventory,
        machine: impl Fn(&M) -> Option<Id<{ Kind::Machine }>>,
        copies: impl Fn(&P) -> BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    ) -> Self {
        let scope = Scope::Named {
            selection: Selection::default(),
            scheduling: environment.scheduling,
            choices: placement.choices.clone(),
            routes: placement.routes.clone(),
            images: images.into_iter().cloned().sorted_unstable_by(|left, right| left.reference.cmp(&right.reference)).collect(),
            inventory: Box::new(inventory),
            ingress: environment.ingress.clone().map(Box::new),
            private_paths: Box::new(placement.paths.clone()),
            basis: None,
            schemas: Vec::new(),
            backup: environment.backup.clone().map(Box::new),
            backup_coverage: environment.backup.as_ref().map(|_| Coverage::of(&placement.resources.instances)),
        };
        let runs = placement.processes.iter().map(|run| Run { on: copies(&run.on), ..run.clone() });
        let placed = |InstancePlacement { hosting, major }: &_| {
            let hosting = match hosting {
                Hosting::Machine { engine, on } => Hosting::Machine { engine: *engine, on: machine(on) },
                Hosting::Provider(offering) => Hosting::Provider(offering.clone()),
            };
            InstancePlacement { hosting, major: *major }
        };
        Self::new((document, Some(environment)), &placement.resources, runs, &machine, placed, scope)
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
        let containers = resources.containers.iter().map(|container| Container { on: machine(&container.on), env: withheld(&container.env), ..container.clone() });
        let daemons = resources.daemons.iter().map(|daemon| Daemon { on: machine(&daemon.on), env: withheld(&daemon.env), ..daemon.clone() });
        Self {
            backend: document.backend.clone(),
            executable: None,
            environment: environment.map_or_else(|| zirbana::literal!(Name, zirbana::reference::LOCAL), |environment| environment.id.name().clone()),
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
        Source::Image(image) => (image.reference().whole(), "bridge"),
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
    let host = |index| if (engine, index) == (Some(ServiceEngine::Postgres), 1) { format!("{name}-{POOLER}") } else { name.to_string() };
    let bridge = engine.filter(|_| local && !proxied).into_iter().flat_map(ports).enumerate().map(|(index, &port)| (port, host(index))).collect();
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

fn withheld<K: Clone + Ord>(env: &BTreeMap<K, String>) -> BTreeMap<K, String> { env.keys().map(|name| (name.clone(), "<withheld>".to_owned())).collect() }

fn roles(share: &Share) -> BTreeMap<&'static str, Vec<String>> {
    let name = &share.native_name;
    let mut relays = queues::roles(share);
    let migrator = matches!(share.kind, ShareKind::Database { structure: Some(_), .. }).then(|| engine_role(name, EngineRole::Migrator));
    let single = [("writer", Some(name.clone())), ("reader", Some(engine_role(name, EngineRole::Reader))), ("migration", migrator), ("mover", relays.next())];
    single.map(|(purpose, role)| (purpose, role.into_iter().collect())).into_iter().chain([("senders", relays.collect::<Vec<_>>())]).filter(|(_, roles)| !roles.is_empty()).collect()
}
