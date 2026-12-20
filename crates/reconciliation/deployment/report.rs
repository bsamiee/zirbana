use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use serde::Serialize;
use zirbana_docker::guest::Guest;
use zirbana_docker::rollout::{ProjectObservation, Steps};
use zirbana_document::catalog::postgres::{EngineRole, Extension, POOLER, Setting, Structure, engine_role};
use zirbana_document::application::{App, Once, app_secret};
use zirbana_document::application::source::Source;
use zirbana_document::catalog::{Member, Routing, interface, major, ports};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Move, Scheduling, Target, Visibility};
use zirbana_document::identity::{Id, Kind, Owner, ProcessReference};
use zirbana_document::measure::{Days, Duration};
use zirbana_document::names::{Name, VariableName};
use zirbana_document::process::{Attempts, Keep, Ready, Restart, Start, Stop};
use zirbana_document::provider::Form;
use zirbana_document::storage::{BackupPolicy, Bucket};
use zirbana_image::acquisition::Image;
use zirbana_plan::connection::{Binding, Bindings};
use zirbana_plan::placement::{Candidates, Placement, Routed};
use zirbana_plan::services::{Home, Share, ShareKind, Work};
use zirbana_plan::services::{Hosting, Instance};
use zirbana_plan::resources::Resources;
use zirbana_plan::resources::Run;
use crate::shares::worked;
use zirbana_shares::postgres::roles;
use zirbana_state::environment::StateBasis;
use zirbana_supervisor::housekeeping::Install;
use crate::services::SchemaInputs;
use crate::application::image::BuildInput;

use self::local::{Effects, effects, observed};
use crate::inventory::Inventory;
use crate::application::process::{ProcessSettings, settings};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Plan {
    pub backend: Name,
    pub environment: Name,
    pub applications: BTreeMap<Name, Application>,
    pub instances: Vec<Service>,
    pub containers: Vec<Unit>,
    pub daemons: Vec<Unit>,
    #[serde(flatten)]
    pub scope: Scope,
}

#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename_all = "lowercase")]
pub enum Scope {
    Local {
        apply: Effects,
        up: Vec<Name>,
        exec: BTreeMap<Name, Vec<Name>>,
        observed: Option<BTreeMap<String, ObservedContainer>>,
    },
    Named {
        scheduling: Scheduling,
        basis: Option<StateBasis>,
        #[serde(rename = "sourceTree", skip_serializing_if = "Option::is_none")]
        source_tree: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        schemas: Vec<Schema>,
        ingress: Option<Box<zirbana_document::environment::Ingress>>,
        #[serde(rename = "privatePaths")]
        private_paths: zirbana_plan::network::Routes,
        #[serde(skip_serializing_if = "Option::is_none")]
        backup: Option<Box<Bucket>>,
        #[serde(rename = "backupPolicy", skip_serializing_if = "Option::is_none")]
        backup_policy: Option<BackupPolicy>,
        routes: Vec<Route>,
        images: Vec<ResolvedImage>,
        #[serde(flatten)]
        inventory: Box<Inventory>,
    },
}

#[derive(Debug, Serialize)]
pub struct Schema {
    pub instance: Name,
    pub owner: Owner,
    pub digest: String,
}

#[derive(Debug, Serialize)]
pub struct Application {
    pub source: String,
    pub access: Option<&'static str>,
    pub needs: BTreeMap<String, Need>,
    pub settings: BTreeMap<VariableName, SettingReference>,
    pub processes: BTreeMap<Name, Process>,
}

#[derive(Debug, Serialize)]
pub struct Need {
    pub category: Category,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessReference>,
    pub role: Option<String>,
    pub variables: Vec<VariableName>,
    pub instance: Option<Name>,
    pub owner: Option<String>,
    pub unresolved: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SettingReference {
    source: &'static str,
    pub input: Option<VariableName>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    pub entry: Option<Vec<String>>,
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub once: Once,
    #[serde(flatten)]
    pub limits: Limits,
    pub on: BTreeMap<Name, NonZero<usize>>,
    pub policy: Policy,
    pub unavailable: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Limits {
    pub memory: Option<NonZero<u64>>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub files: Option<NonZero<u32>>,
}

#[derive(Debug, Serialize)]
pub struct Policy {
    pub start: Start,
    pub restart: Restart,
    pub attempts: Option<NonZero<u32>>,
    pub ready: Option<Ready<NonZero<u16>>>,
    pub stop: Stopping,
}

#[derive(Debug, Serialize)]
pub struct Stopping {
    pub signal: Option<zirbana_document::process::Signal>,
    pub within: Duration,
}

#[derive(Debug, Serialize)]
pub struct Unit {
    pub name: Name,
    pub on: Option<Name>,
    pub port: Option<NonZero<u16>>,
    pub image: Option<String>,
    pub scope: Option<zirbana_document::host::Scope>,
    pub after: Vec<Name>,
    #[serde(flatten)]
    pub limits: Limits,
    pub policy: Policy,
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
    pub id: Option<Id<{ Kind::Instance }>>,
    pub name: Name,
    pub category: Category,
    pub on: Option<Name>,
    pub form: Option<Form>,
    pub member: Option<Member>,
    pub major: Option<NonZero<u16>>,
    pub r#move: Option<Move>,
    pub bridge: BTreeMap<NonZero<u16>, String>,
    pub proxy: Option<Name>,
    pub ready: BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>,
    pub shares: Vec<Owned>,
}

#[derive(Debug, Serialize)]
pub struct Owned {
    pub owner: String,
    pub name: String,
    pub replicas: usize,
    pub roles: BTreeMap<&'static str, Vec<String>>,
    #[serde(flatten)]
    pub kind: SharePolicy,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SharePolicy {
    Database { extensions: BTreeSet<Extension>, settings: BTreeMap<String, Setting>, structure: Option<Structure>, queues: Vec<WorkHome>, streams: Vec<WorkHome> },
    Bucket { public: bool, expire: Option<Days>, lock: bool },
    Prefix,
    Project,
}

#[derive(Debug, Serialize)]
pub struct WorkHome {
    pub name: String,
    #[serde(flatten)]
    pub home: Destination,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Destination {
    Stored { retention: Duration, senders: Vec<String> },
    Forwarded { receiver: Name },
}

#[derive(Debug, Serialize)]
pub struct Route {
    pub name: String,
    pub to: String,
    pub visibility: Visibility,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<zirbana_document::provider::cloudflare::Edge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration>,
}

#[derive(Debug, Serialize)]
pub struct ResolvedImage {
    pub reference: String,
    pub registry: Option<String>,
    pub digest: String,
}

#[derive(Debug, Default)]
pub struct Local<C = Option<Steps>> {
    pub guest: Option<Guest>,
    pub restarted: Vec<String>,
    pub install: Vec<Install>,
    pub acquisitions: Vec<Image>,
    pub containers: C,
    pub services: Vec<Name>,
    pub deferred_services: bool,
    pub daemons: zirbana_supervisor::jobs::Plan,
}

// --- [PROJECTION] ----------------------------------------------------------------------

impl Plan {
    #[must_use]
    pub const fn inventory(&self) -> Option<&Inventory> {
        match &self.scope {
            Scope::Named { inventory, .. } => Some(inventory),
            Scope::Local { .. } => None,
        }
    }

    #[must_use]
    pub fn assets(&self) -> &[(zirbana_document::machine::assets::AssetKey, Option<zirbana_vendors::compute::assets::Resource>)] {
        self.inventory().map_or(&[], |inventory| &inventory.assets)
    }

    #[must_use]
    pub fn partial(&self) -> bool {
        (match &self.scope {
            Scope::Local { apply, .. } => apply.daemons.iter().chain(&apply.engine).any(|effect| effect.change == local::Action::Blocked),
            Scope::Named { inventory, .. } => inventory.partial()
        }) || self.applications.values().any(|app| app.needs.values().any(|need| need.unresolved.is_some()) || app.processes.values().any(|process| process.unavailable.is_some()))
    }

    pub(crate) fn record_inputs(&mut self, state: Option<StateBasis>, input: Option<&BuildInput>, definitions: &SchemaInputs) {
        if let Scope::Named { basis, source_tree, schemas, .. } = &mut self.scope {
            *basis = state;
            *source_tree = input.map(|source| source.identity().0);
            *schemas = definitions.digests().map(|(instance, owner, digest)| Schema {
                instance: instance.clone(), owner: owner.clone(), digest: digest.to_owned()
            }).collect();
        }
    }

    pub(crate) fn server(&self, name: &Name) -> Option<&zirbana_vendors::compute::Instance> { self.inventory()?.machines.get(name)?.server.as_ref() }

    pub(crate) fn observe_local(&mut self, project: &ProjectObservation) {
        if let Scope::Local { observed: evidence, .. } = &mut self.scope {
            *evidence = Some(observed(project));
        }
    }

    pub(crate) fn execute_local(&mut self, operations: &crate::services::Operations) {
        if let Scope::Local { apply, .. } = &mut self.scope {
            apply.executing(operations);
        }
    }

    pub(crate) fn protected_scope(&self) -> Result<Vec<u8>, serde_json::Error> {
        let ingress = match &self.scope {
            Scope::Named { scheduling, routes, ingress, private_paths, .. } => Some((scheduling, routes, ingress, private_paths)),
            Scope::Local { .. } => None,
        };
        serde_json::to_vec(&(&self.instances, &self.containers, &self.daemons, ingress))
    }

    pub(crate) fn declaration(&self) -> Result<Vec<u8>, serde_json::Error> {
        let deployment = match &self.scope {
            Scope::Named { scheduling, routes, images, ingress, private_paths, .. } => Some((scheduling, routes, images, ingress, private_paths)),
            Scope::Local { .. } => None,
        };
        serde_json::to_vec(&(&self.backend, &self.environment, &self.applications, &self.instances, &self.containers, &self.daemons, deployment))
    }

    #[must_use]
    pub fn local(document: &Document, resources: &Resources, local: &Local, seen: Option<&ProjectObservation>) -> Self {
        let bindings = Bindings::new(&resources.instances);
        let applications = document
            .apps
            .iter()
            .map(|app| {
                let processes = app.processes()
                    .map(|(name, process)| {
                        let (ProcessSettings { port, published, ready, entry }, unavailable) = match settings(app, (name, process)) {
                            Ok(settings) => (settings, None),
                            Err(error) => (ProcessSettings { port: app.serving_port(process), published: None, entry: None, ready: None }, Some(error.to_string())),
                        };
                        let restart = if process.once.is_task() { Restart::Never } else { Restart::Always };
                        let keep = Keep { start: Start::Manual, restart, ready, stop: process.keep.stop, .. };
                        (
                            name.clone(),
                            Process {
                                entry,
                                port,
                                published,
                                once: process.once.clone(),
                                limits: Limits { memory: process.memory.map(|size| size.0), cpus: process.cpus, gpus: process.gpus, ..Limits::default() },
                                on: BTreeMap::new(),
                                policy: Policy::from(&keep),
                                unavailable,
                            },
                        )
                    })
                    .collect();
                let access = Some(if matches!(app.source, Source::Files(_)) { "loopback" } else { "bridge" });
                (app.id.name().clone(), application(app, processes, &bindings, access, None))
            })
            .collect::<BTreeMap<_, _>>();
        let up = applications.keys().cloned().collect();
        let exec = document
            .apps
            .iter()
            .map(|app| {
                let selected = bindings.needed(app);
                (app.id.name().clone(), selected.into_iter().map(Instance::<Member>::name).cloned().collect())
            })
            .collect();
        let proxy = resources.instances.iter().find(|instance| instance.category == Category::ReverseProxy).map(Instance::<Member>::name).cloned();
        let instances = resources
            .instances
            .iter()
            .map(|instance| {
                let (name, member) = (instance.name(), instance.placed);
                let (bridge, proxy) = match interface(instance.category).routing {
                    Routing::Direct => (bridge(name, member), None),
                    Routing::Proxied => (BTreeMap::new(), proxy.clone()),
                };
                Service { bridge, proxy, ..service(instance, Some(member), None, None, Some(major(member))) }
            })
            .collect();
        let (containers, daemons) = units(resources, |()| None);
        let scope = Scope::Local { apply: effects(local), up, exec, observed: seen.map(observed) };
        Self { backend: document.backend.clone(), environment: zirbana_document::literal!(Name, zirbana_document::identity::LOCAL), applications, instances, containers, daemons, scope }
    }

    #[must_use]
    pub fn named<'image>(document: &Document, environment: &Environment, placement: &Placement, images: impl IntoIterator<Item = &'image Image>, inventory: Inventory) -> Self {
        Self::project(document, environment, placement, images, inventory, |on| Some(on.name().clone()), |on| on.iter().map(|(machine, &count)| (machine.name().clone(), count)).collect())
    }

    pub(crate) fn unplaced<'image>(document: &Document, environment: &Environment, placement: &Placement<Candidates, Candidates>, images: impl IntoIterator<Item = &'image Image>, inventory: Inventory) -> Self {
        Self::project(document, environment, placement, images, inventory, |_| None, |_| BTreeMap::new())
    }

    fn project<'image, M, P>(
        document: &Document,
        environment: &Environment,
        placement: &Placement<M, P>,
        images: impl IntoIterator<Item = &'image Image>,
        inventory: Inventory,
        machine: impl Fn(&M) -> Option<Name>,
        copies: impl Fn(&P) -> BTreeMap<Name, NonZero<usize>>,
    ) -> Self {
        let mut runs = BTreeMap::<_, BTreeMap<_, _>>::new();
        let apps = document.apps.iter().map(|app| (&app.id, app)).collect::<BTreeMap<_, _>>();
        for run @ Run { process, port, published, memory, cpus, gpus, on, keep, once, .. } in &placement.processes {
            let command = apps.get(&process.app).map(|app| run.command(&app.source)).transpose();
            let (entry, unavailable) = match command {
                Ok(entry) => (entry.flatten().map(|words| words.iter().cloned().collect()), inventory.unscheduled.clone()),
                Err(error) => (None, Some(error.to_string())),
            };
            let row = Process {
                entry,
                port: *port,
                published: *published,
                once: once.clone(),
                limits: Limits { memory: memory.map(|size| size.0), cpus: *cpus, gpus: *gpus, ..Limits::default() },
                on: copies(on),
                policy: Policy::from(keep),
                unavailable,
            };
            runs.entry(&process.app).or_default().insert(process.process.clone(), row);
        }
        let bindings = Bindings::new(&placement.resources.instances);
        let applications = document
            .apps
            .iter()
            .filter_map(|app| {
                let processes = runs.remove(&app.id)?;
                Some((app.id.name().clone(), application(app, processes, &bindings, None, Some(environment))))
            })
            .collect();
        let instances = placement
            .resources
            .instances
            .iter()
            .map(|instance| {
                let (member, on, form) = match &instance.placed.form {
                    Hosting::Machine { member, on } => (Some(*member), machine(on), None),
                    Hosting::Vendor(form) => (None, None, Some(form.clone())),
                };
                Service { r#move: instance.placed.r#move, ..service(instance, member, on, form, instance.placed.major.or_else(|| member.map(major))) }
            })
            .collect();
        let (containers, daemons) = units(&placement.resources, machine);
        let routes = placement
            .routes
            .iter()
            .map(|Routed { fqdn, route, .. }| {
                let name = format!("{fqdn}{}", route.path.iter().format_with("", |path, write| write(&path.as_ref())));
                let to = match &route.target {
                    Target::Process(process) => format!("{}.{}", process.app.name(), process.process),
                    Target::Container(container) => container.to_string(),
                    Target::Identity => "identity".to_owned(),
                };
                Route { name, to, visibility: route.visibility, edge: route.edge.clone(), timeout: route.timeout }
            })
            .sorted_unstable_by(|first, second| (&first.name, first.visibility, &first.to).cmp(&(&second.name, second.visibility, &second.to)))
            .collect();
        let images = images
            .into_iter()
            .map(|image| ResolvedImage { reference: image.source.reference.clone(), registry: image.source.signer.as_ref().map(|signer| signer.host.to_string()), digest: image.digest.to_string() })
            .sorted_unstable_by(|left, right| (&left.reference, &left.digest, &left.registry).cmp(&(&right.reference, &right.digest, &right.registry)))
            .collect();
        let scope = Scope::Named {
            scheduling: environment.scheduling,
            routes, images, inventory: Box::new(inventory),
            ingress: environment.ingress.clone().map(Box::new),
            private_paths: placement.paths().clone(),
            basis: None, source_tree: None, schemas: Vec::new(),
            backup: environment.backup.clone().map(Box::new),
            backup_policy: environment.backup_policy,
        };
        Self { backend: document.backend.clone(), environment: environment.id.name().clone(), applications, instances, containers, daemons, scope }
    }
}

impl From<&Keep<Start, Restart, NonZero<u16>>> for Policy {
    fn from(keep: &Keep<Start, Restart, NonZero<u16>>) -> Self {
        let Keep { start, restart, attempts, ready, stop: Stop { signal, within } } = keep;
        let attempts = match attempts {
            Attempts::Unlimited => None,
            Attempts::Count(count) => Some(*count),
        };
        Self { start: *start, restart: *restart, attempts, ready: ready.clone(), stop: Stopping { signal: *signal, within: *within } }
    }
}

fn application<'app, P>(app: &'app App, processes: BTreeMap<Name, Process>, bindings: &Bindings<'app, P>, access: Option<&'static str>, environment: Option<&Environment>) -> Application {
    let source = match &app.source {
        Source::Files(files) => format!("files at {}", files.folder.display()),
        Source::Base(base) => format!("build at {}", base.folder().display()),
        Source::Image(image) => image.reference().whole(),
    };
    let needs = bindings.resolve(app)
        .map(|(key, need, binding)| {
            let (instance, owner, process, unresolved) = match binding {
                Ok(Binding::Service(binding)) => (Some(binding.instance.name().clone()), Some(binding.share.owner.to_string()), None, None),
                Ok(Binding::Process(target)) => (None, None, Some(target.clone()), None),
                Err(error) => (None, None, None, Some(error.to_string())),
            };
            let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().map(|role| role.to_string()));
            (key.to_string(), Need { category: need.category, process, role, variables: need.fields.into_iter().map(|field| field.variable).collect(), instance, owner, unresolved })
        })
        .collect();
    let overrides = environment.and_then(|environment| environment.settings.iter().find(|set| set.app == app.id));
    let settings = app
        .settings
        .iter()
        .map(|(key, setting)| {
            let reference = match setting {
                zirbana_document::application::Setting::Secret => SettingReference { source: "input", input: Some(app_secret(&app.id, key)) },
                zirbana_document::application::Setting::Plain(_) if overrides.is_some_and(|set| set.values.contains_key(key)) => SettingReference { source: "environment", input: None },
                zirbana_document::application::Setting::Plain(_) => SettingReference { source: "declaration", input: None },
            };
            (VariableName::from(key), reference)
        })
        .collect();
    Application { source, access, needs, settings, processes }
}

fn units<M, P>(resources: &Resources<M, P>, machine: impl Fn(&M) -> Option<Name>) -> (Vec<Unit>, Vec<Unit>) {
    let containers = resources
        .containers
        .iter()
        .map(|container| Unit {
            name: container.id.name().clone(),
            on: machine(&container.on),
            port: container.port,
            image: Some(container.image.whole()),
            scope: None,
            after: Vec::new(),
            limits: Limits::default(),
            policy: Policy::from(&container.keep),
        })
        .collect();
    let daemons = resources
        .daemons
        .iter()
        .map(|daemon| Unit {
            name: daemon.id.name().clone(),
            on: machine(&daemon.on),
            port: None,
            image: None,
            scope: Some(daemon.scope),
            after: daemon.after.iter().map(|id| id.name().clone()).collect(),
            limits: Limits { memory: daemon.limits.memory.map(|size| size.0), cpus: daemon.limits.cpus, files: daemon.limits.files, ..Limits::default() },
            policy: Policy::from(&daemon.keep),
        })
        .collect();
    (containers, daemons)
}

fn service<P>(instance: &Instance<P>, member: Option<Member>, on: Option<Name>, form: Option<Form>, major: Option<NonZero<u16>>) -> Service {
    let ready = member.and_then(|member| zirbana_document::catalog::form(instance.category, member)).map_or_else(BTreeMap::new, |service| service.readiness());
    Service {
        id: instance.declared().cloned(),
        name: instance.name().clone(),
        category: instance.category,
        on,
        form,
        member,
        major,
        r#move: None,
        bridge: BTreeMap::new(),
        proxy: None,
        ready,
        shares: instance.shares.iter().map(|share| owned(share, member == Some(Member::Postgres))).collect(),
    }
}

fn bridge(name: &Name, member: Member) -> BTreeMap<NonZero<u16>, String> {
    ports(member)
        .iter()
        .enumerate()
        .map(|(index, &port)| {
            let host = match (member, index) {
                (Member::Postgres, 1) => format!("{name}-{POOLER}"),
                _ => name.to_string(),
            };
            (port, host)
        })
        .collect()
}
fn owned(share: &Share, postgres: bool) -> Owned {
    let Share { owner, kind, spelling, replicas } = share;
    let mut roles_by_use = BTreeMap::new();
    let kind = match kind {
        ShareKind::Database { extensions, settings, structure, queues, streams } => {
            if postgres {
                let read = engine_role(spelling, EngineRole::Reader);
                let migration = structure.as_ref().map(|_| vec![engine_role(spelling, EngineRole::Migrator)]);
                let (work, _) = worked(queues, streams);
                roles_by_use.extend([Some(("writer", vec![spelling.clone()])), Some(("reader", vec![read])), migration.map(|roles| ("migration", roles))].into_iter().flatten());
                let mut roles = roles(spelling, &work);
                roles_by_use.extend(roles.next().map(|mover| ("mover", vec![mover])));
                let senders = roles.collect::<Vec<_>>();
                roles_by_use.extend((!senders.is_empty()).then_some(("senders", senders)));
            }
            let work = |Work { name, home }: &Work| {
                let home = match home {
                    Home::Here { retention, senders } => Destination::Stored { retention: *retention, senders: senders.keys().map(ToString::to_string).collect() },
                    Home::There(app) => Destination::Forwarded { receiver: app.name().clone() },
                };
                WorkHome { name: name.to_string(), home }
            };
            SharePolicy::Database {
                extensions: extensions.clone(),
                settings: settings.clone(),
                structure: structure.clone(),
                queues: queues.iter().map(work).collect(),
                streams: streams.iter().map(work).collect(),
            }
        }
        ShareKind::Bucket(bucket) => SharePolicy::Bucket { public: bucket.public, expire: bucket.expire, lock: bucket.lock },
        ShareKind::Prefix => SharePolicy::Prefix,
        ShareKind::Identity(_) => SharePolicy::Project,
    };
    Owned { owner: owner.to_string(), name: spelling.clone(), replicas: *replicas, roles: roles_by_use, kind }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod display;
pub mod local;
