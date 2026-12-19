use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use serde::Serialize;
use zirbana_docker::{Guest, ProjectObservation, Steps};
use zirbana_document::postgres::{EngineRole, Extension, POOLER, Setting, Structure, engine_role};
use zirbana_document::{
    App, Attempts, Category, Days, Document, Duration, Environment, Form, Id, Keep, Kind, Member, Move, Name, Ready, Restart, Routing, Scheduling, Source, Start, Stop, Target, VariableName,
    app_secret, interface, major, ports, processes,
};
use zirbana_image::Image;
use zirbana_plan::{Home, Hosting, Instance, Placement, Resources, Routed, Run, Share, ShareKind, Work, bindings, needed};
use zirbana_shares::postgres::{roles, worked};
use zirbana_supervisor::Install;

use self::local::{Effects, effects, observed};
use crate::Inventory;
use crate::application::process::{ProcessSettings, settings};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Plan {
    backend: Name,
    environment: Name,
    applications: BTreeMap<Name, Application>,
    instances: Vec<Service>,
    containers: Vec<Unit>,
    daemons: Vec<Unit>,
    #[serde(flatten)]
    scope: Scope,
}

#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename_all = "lowercase")]
enum Scope {
    Local {
        apply: Effects,
        up: Vec<Name>,
        exec: BTreeMap<Name, Vec<Name>>,
        observed: Option<BTreeMap<String, ObservedContainer>>,
    },
    Named {
        scheduling: &'static str,
        routes: Vec<Route>,
        images: Vec<ResolvedImage>,
        #[serde(flatten)]
        inventory: Inventory,
    },
}

#[derive(Debug, Serialize)]
struct Application {
    source: String,
    access: Option<&'static str>,
    needs: BTreeMap<String, Need>,
    settings: BTreeMap<VariableName, SettingReference>,
    processes: BTreeMap<Name, Process>,
}

#[derive(Debug, Serialize)]
struct Need {
    category: String,
    role: Option<String>,
    variables: Vec<VariableName>,
    instance: Option<Name>,
    owner: Option<String>,
    unresolved: Option<String>,
}

#[derive(Debug, Serialize)]
struct SettingReference {
    source: &'static str,
    input: Option<VariableName>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    entry: Option<Vec<String>>,
    port: Option<NonZero<u16>>,
    published: Option<NonZero<u16>>,
    once: bool,
    #[serde(flatten)]
    limits: Limits,
    on: BTreeMap<Name, NonZero<usize>>,
    policy: Policy,
    unavailable: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct Limits {
    memory: Option<NonZero<u64>>,
    cpus: Option<NonZero<u16>>,
    gpus: Option<NonZero<u16>>,
    files: Option<NonZero<u32>>,
}

#[derive(Debug, Serialize)]
struct Policy {
    start: &'static str,
    restart: String,
    attempts: Option<NonZero<u32>>,
    ready: Option<Ready<NonZero<u16>>>,
    stop: Stopping,
}

#[derive(Debug, Serialize)]
struct Stopping {
    signal: Option<String>,
    within: Duration,
}

#[derive(Debug, Serialize)]
struct Unit {
    name: Name,
    on: Option<Name>,
    port: Option<NonZero<u16>>,
    image: Option<String>,
    scope: Option<String>,
    after: Vec<Name>,
    #[serde(flatten)]
    limits: Limits,
    policy: Policy,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ObservedContainer {
    status: Option<ContainerStateStatusEnum>,
    health: Option<HealthStatusEnum>,
    exit_code: Option<i64>,
    ports: BTreeMap<String, Vec<core::net::SocketAddr>>,
}

#[derive(Debug, Serialize)]
struct Service {
    id: Option<Id<{ Kind::Instance }>>,
    name: Name,
    category: String,
    on: Option<Name>,
    form: Option<Form>,
    member: Option<String>,
    major: Option<NonZero<u16>>,
    r#move: Option<&'static str>,
    bridge: BTreeMap<NonZero<u16>, String>,
    proxy: Option<Name>,
    ready: BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>,
    shares: Vec<Owned>,
}

#[derive(Debug, Serialize)]
struct Owned {
    owner: String,
    name: String,
    replicas: usize,
    roles: BTreeMap<&'static str, Vec<String>>,
    #[serde(flatten)]
    kind: SharePolicy,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum SharePolicy {
    Database { extensions: BTreeSet<Extension>, settings: BTreeMap<String, Setting>, structure: Option<Structure>, queues: Vec<WorkHome>, streams: Vec<WorkHome> },
    Bucket { public: bool, expire: Option<Days>, lock: bool },
    Prefix,
    Project,
}

#[derive(Debug, Serialize)]
struct WorkHome {
    name: String,
    #[serde(flatten)]
    home: Destination,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Destination {
    Stored { retention: Duration, senders: Vec<String> },
    Forwarded { receiver: Name },
}

#[derive(Debug, Serialize)]
struct Route {
    name: String,
    to: String,
}

#[derive(Debug, Serialize)]
struct ResolvedImage {
    reference: String,
    registry: Option<String>,
    digest: String,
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
    pub daemons: Vec<Vec<zirbana_supervisor::Change>>,
}

// --- [PROJECTION] ----------------------------------------------------------------------

impl Plan {
    pub(crate) fn server(&self, name: &Name) -> Option<&zirbana_vendors::compute::Instance> {
        let Scope::Named { inventory, .. } = &self.scope else { return None };
        inventory.machines.get(name)?.server.as_ref()
    }

    pub(crate) fn declaration(&self) -> Result<Vec<u8>, serde_json::Error> {
        let images = match &self.scope {
            Scope::Named { images, .. } => images.as_slice(),
            Scope::Local { .. } => &[],
        };
        serde_json::to_vec(&(&self.backend, &self.environment, &self.applications, &self.instances, &self.containers, &self.daemons, images))
    }

    #[must_use]
    pub fn local(document: &Document, resources: &Resources, local: &Local, seen: Option<&ProjectObservation>) -> Self {
        let applications = document
            .apps
            .iter()
            .map(|app| {
                let processes = processes(app)
                    .map(|(name, process)| {
                        let (ProcessSettings { port, published, ready, entry }, unavailable) = match settings(app, (&name, process)) {
                            Ok(settings) => (settings, None),
                            Err(error) => (ProcessSettings { port: process.port, published: None, entry: None, ready: None }, Some(error.to_string())),
                        };
                        let restart = if process.once { Restart::Never } else { Restart::Always };
                        let keep = Keep { start: Start::Manual, restart, ready, stop: process.keep.stop, .. };
                        (
                            name.into_owned(),
                            Process {
                                entry,
                                port,
                                published,
                                once: process.once,
                                limits: Limits { memory: process.memory.map(|size| size.0), cpus: process.cpus, gpus: process.gpus, ..Limits::default() },
                                on: BTreeMap::new(),
                                policy: Policy::from(&keep),
                                unavailable,
                            },
                        )
                    })
                    .collect();
                let access = Some(if matches!(app.source, Source::Files(_)) { "loopback" } else { "bridge" });
                (app.id.name().clone(), application(app, processes, &resources.instances, access, None))
            })
            .collect::<BTreeMap<_, _>>();
        let up = applications.keys().cloned().collect();
        let exec = document
            .apps
            .iter()
            .map(|app| {
                let selected = needed::<Member, &Instance>(app, resources.instances.iter().collect());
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
        let scope = Scope::Local { apply: effects(local, None), up, exec, observed: seen.map(observed) };
        Self { backend: document.backend.clone(), environment: zirbana_document::literal!(Name, zirbana_document::LOCAL), applications, instances, containers, daemons, scope }
    }

    #[must_use]
    pub fn named(document: &Document, environment: &Environment, placement: &Placement, images: &[Image], inventory: Inventory) -> Self {
        let mut runs = BTreeMap::<_, BTreeMap<_, _>>::new();
        for Run { process, entry, port, memory, cpus, gpus, on, keep } in &placement.processes {
            let row = Process {
                entry: entry.as_ref().map(|words| words.iter().cloned().collect()),
                port: *port,
                published: None,
                once: keep.restart == Restart::Never,
                limits: Limits { memory: memory.map(|size| size.0), cpus: *cpus, gpus: *gpus, ..Limits::default() },
                on: match inventory.unscheduled {
                    None => on.iter().map(|(machine, &count)| (machine.name().clone(), count)).collect(),
                    Some(_) => BTreeMap::new(),
                },
                policy: Policy::from(keep),
                unavailable: inventory.unscheduled.clone(),
            };
            runs.entry(&process.app).or_default().insert(process.process.clone(), row);
        }
        let applications = document
            .apps
            .iter()
            .filter_map(|app| {
                let processes = runs.remove(&app.id)?;
                Some((app.id.name().clone(), application(app, processes, &placement.resources.instances, None, Some(environment))))
            })
            .collect();
        let instances = placement
            .resources
            .instances
            .iter()
            .map(|instance| {
                let (member, on, form) = match &instance.placed.form {
                    Hosting::Machine { member, on } => (Some(*member), Some(on.name().clone()), None),
                    Hosting::Vendor(form) => (None, None, Some(form.clone())),
                };
                let movement = instance.placed.r#move.map(|movement| match movement {
                    Move::Physical => "physical",
                    Move::Logical => "logical",
                    Move::Copy => "copy",
                    Move::Import => "import",
                });
                Service { r#move: movement, ..service(instance, member, on, form, instance.placed.major.or_else(|| member.map(major))) }
            })
            .collect();
        let (containers, daemons) = units(&placement.resources, |on| Some(on.name().clone()));
        let routes = placement
            .routes
            .iter()
            .map(|Routed { zone, subdomain, route }| {
                let prefix = subdomain.iter().format_with("", |labels, write| write(&format_args!("{labels}.")));
                let name = format!("{prefix}{}{}", zone.domain, route.path.iter().format_with("", |path, write| write(&path.as_ref())));
                let to = match &route.target {
                    Target::Process(process) => format!("{}.{}", process.app.name(), process.process),
                    Target::Container(container) => container.to_string(),
                    Target::Identity => "identity".to_owned(),
                };
                Route { name, to }
            })
            .sorted_unstable_by(|first, second| first.name.cmp(&second.name))
            .collect();
        let images = images
            .iter()
            .map(|image| ResolvedImage { reference: image.source.reference.clone(), registry: image.source.signer.as_ref().map(|signer| signer.host.to_string()), digest: image.digest.to_string() })
            .collect();
        let scheduling = match environment.scheduling {
            Scheduling::Machine => "machine",
            Scheduling::Cluster => "cluster",
        };
        let scope = Scope::Named { scheduling, routes, images, inventory };
        Self { backend: document.backend.clone(), environment: environment.id.name().clone(), applications, instances, containers, daemons, scope }
    }
}

impl From<&Keep<Start, Restart, NonZero<u16>>> for Policy {
    fn from(keep: &Keep<Start, Restart, NonZero<u16>>) -> Self {
        let Keep { start, restart, attempts, ready, stop: Stop { signal, within } } = keep;
        let start = match start {
            Start::Boot => "boot",
            Start::Login => "login",
            Start::Manual => "manual",
        };
        let attempts = match attempts {
            Attempts::Unlimited => None,
            Attempts::Count(count) => Some(*count),
        };
        Self { start, restart: restart.to_string(), attempts, ready: ready.clone(), stop: Stopping { signal: signal.map(|signal| signal.to_string()), within: *within } }
    }
}

fn application<P>(app: &App, processes: BTreeMap<Name, Process>, instances: &[Instance<P>], access: Option<&'static str>, environment: Option<&Environment>) -> Application {
    let source = match &app.source {
        Source::Files(files) => format!("files at {}", files.folder.display()),
        Source::Base(base) => format!("build at {}", base.folder().display()),
        Source::Image(image) => image.reference.whole(),
    };
    let needs = bindings(app, instances)
        .map(|(key, need, binding)| {
            let (instance, owner, unresolved) = match binding {
                Ok(binding) => (Some(binding.instance.name().clone()), Some(binding.share.owner.to_string()), None),
                Err(error) => (None, None, Some(error.to_string())),
            };
            let role = need.client_type.map(|client| client.to_string()).or_else(|| need.request.queue_role().map(|role| role.to_string()));
            (key.to_string(), Need { category: need.category.to_string(), role, variables: need.variables.into_iter().map(|(_, name)| name).collect(), instance, owner, unresolved })
        })
        .collect();
    let overrides = environment.and_then(|environment| environment.settings.iter().find(|set| set.app == app.id));
    let settings = app
        .settings
        .iter()
        .map(|(key, setting)| {
            let reference = match setting {
                zirbana_document::Setting::Secret => SettingReference { source: "input", input: Some(app_secret(&app.id, key)) },
                zirbana_document::Setting::Plain(_) if overrides.is_some_and(|set| set.values.contains_key(key)) => SettingReference { source: "environment", input: None },
                zirbana_document::Setting::Plain(_) => SettingReference { source: "declaration", input: None },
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
            scope: Some(daemon.scope.to_string()),
            after: daemon.after.iter().map(|id| id.name().clone()).collect(),
            limits: Limits { memory: daemon.limits.memory.map(|size| size.0), cpus: daemon.limits.cpus, files: daemon.limits.files, ..Limits::default() },
            policy: Policy::from(&daemon.keep),
        })
        .collect();
    (containers, daemons)
}

fn service<P>(instance: &Instance<P>, member: Option<Member>, on: Option<Name>, form: Option<Form>, major: Option<NonZero<u16>>) -> Service {
    let ready = member.and_then(|member| zirbana_document::form(instance.category, member)).map_or_else(BTreeMap::new, |service| service.readiness());
    Service {
        id: instance.declared().cloned(),
        name: instance.name().clone(),
        category: instance.category.to_string(),
        on,
        form,
        member: member.map(|member| member.to_string()),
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
        ShareKind::Project => SharePolicy::Project,
    };
    Owned { owner: owner.to_string(), name: spelling.clone(), replicas: *replicas, roles: roles_by_use, kind }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod display;
mod local;
