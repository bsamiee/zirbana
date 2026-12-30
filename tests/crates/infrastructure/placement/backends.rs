use core::{fmt, iter, num::NonZero};

use nonempty_collections::{NEVec, nev};
use proptest::array::{uniform3, uniform4};
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::subsequence;
use proptest::{bool::weighted, collection::vec, option};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::app::source::{Base, Source};
use zirbana::container::Container;
use zirbana::daemon::{CommandLine, Daemon, Supervision};
use zirbana::hosting::{ComputeTargets, HostedService, Instance, Place, Replicas, ResourceKind, Workload};
use zirbana::machine::{Capacity, Machine, MachineReference, Ssh};
use zirbana::names::{Host, Key, Name};
use zirbana::network::{Subnet, Vpc};
use zirbana::project::Document;
use zirbana::provider::{DnsZone, Zone, cloudflare};
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions};
use zirbana::resource::queue::{Queue, Receive};
use zirbana::resource::stream::Stream;
use zirbana::route::{Ingress, Route, Subdomain, Target};
use zirbana::{environment::Environment, errors::InvalidValue};
use zirbana::{resource::Kv, resource::Request, resource::bucket::Bucket, resource::postgres::Postgres};
use zirbana_placement::inventory::{Evidence, Limits};
use zirbana_service_manager::supervision::Logs;

use crate::solutions::observed;

// --- [VALUES] --------------------------------------------------------------------------

const APPS: [&str; 4] = ["api", "blog", "desk", "shop"];

const FEATURES: [Feature; 4] = [Feature::Ingress, Feature::HostedBuckets, Feature::PinnedInstance, Feature::Programs];

const MACHINES: [&str; 3] = ["box", "far", "web"];

const REQUESTS: [&str; 8] = ["audit", "cache", "db", "events", "files", "jobs", "media", "sessions"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Backend {
    pub document: Document,
    pub environment: Environment,
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&serde_json::to_string(&self.document).map_err(|_| fmt::Error)?) }
}

#[derive(Debug, Clone)]
struct AppDefinition {
    name: &'static str,
    requests: Vec<&'static str>,
    calls: Vec<&'static str>,
    tasks: Vec<(&'static str, Trigger)>,
    copies: NonZero<u16>,
    sends: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    Ingress,
    HostedBuckets,
    PinnedInstance,
    Programs,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn backends() -> impl Strategy<Value = Backend> {
    let processes = subsequence(vec![("migrate", Trigger::Release), ("work", Trigger::Continuous)], 0..=2);
    let replicas = (1_u16..=3).prop_filter_map("positive replica count", NonZero::new);
    let requested = (subsequence(&REQUESTS[..], 0..=REQUESTS.len()), uniform3(any::<bool>()), processes, replicas, any::<bool>());
    vec(requested, 1..=APPS.len()).prop_flat_map(|drawn| {
        let definitions = APPS.into_iter().enumerate().zip(drawn).map(|((index, name), (requests, calls, tasks, copies, sends))| {
            let calls = APPS.into_iter().take(index).zip(calls).filter_map(|(app, called)| called.then_some(app)).collect();
            AppDefinition { name, requests, calls, tasks, copies, sends }
        });
        let definitions = definitions.collect::<Vec<_>>();
        let names = definitions.iter().map(|definition| definition.name).collect::<Vec<_>>();
        let server = option::of(subsequence(names, 0..=definitions.len()));
        let options = (1..=MACHINES.len(), option::of(0..definitions.len()), uniform3(server), subsequence(&FEATURES[..], 0..=FEATURES.len()));
        options.prop_map(move |(machines, receiver, servers, features)| {
            let compile = || -> Result<Backend, Box<dyn core::error::Error>> {
                let apps = definitions.iter().enumerate().map(|(index, definition)| app(index, definition, receiver)).collect::<Result<_, _>>()?;
                let hosted = features.contains(&Feature::HostedBuckets).then_some(HostedService::CloudflareR2 {}).into_iter().collect();
                let environment = environment(&definitions, machines, &servers, &features)?;
                let document = Document { apps, hosted, environments: vec![environment.clone()], ..Document::new(Name::try_new("studio")?) };
                Ok(Backend { document: document.compile()?.into_document(), environment })
            };
            #[expect(clippy::expect_used, reason = "Each draw names what the same draw declares")]
            compile().expect("a drawn backend compiles")
        })
    })
}

pub fn partly_read() -> impl Strategy<Value = (Backend, Evidence)> {
    backends().prop_flat_map(|backend| {
        let machines = vec(uniform4(weighted(0.7)), backend.environment.machines.len());
        (Just(backend), machines).prop_map(|(backend, machines)| {
            let evidence = observed(&backend.environment);
            let machines = evidence.machines.into_iter().zip(machines).map(|((name, limits), [cpus, memory, gpus, disk])| {
                let cpus = limits.cpus.filter(|_| cpus);
                let gpus = limits.gpus.filter(|_| gpus);
                (name, Limits { cpus, gpus, memory_bytes: limits.memory_bytes.filter(|_| memory), disk_bytes: limits.disk_bytes.filter(|_| disk), ..limits })
            });
            (backend, Evidence { machines: machines.collect(), ..evidence })
        })
    })
}

fn app(index: usize, definition: &AppDefinition, receiver: Option<usize>) -> Result<App, InvalidValue> {
    let AppDefinition { name, requests, calls, tasks, sends, .. } = definition;
    let database = requests.iter().find(|key| matches!(**key, "audit" | "db")).copied().map(Key::try_new).transpose()?;
    let mail = Queue { name: Some(Name::try_new("mail")?), .. };
    let mail = match receiver {
        Some(receiver) if receiver == index => Some(Request::Receive(Receive { queue: mail.try_into()?, database: database.clone() })),
        Some(_) if *sends => Some(Request::Queue(Queue { database: database.clone(), ..mail })),
        _ => None,
    };
    let owned = requests.iter().map(|&key| {
        let request = match key {
            "cache" => Request::Cache(ResourceOptions::default()),
            "sessions" => Request::Kv(Kv::default()),
            "events" => Request::Stream(Stream { database: database.clone(), .. }),
            "jobs" => Request::Queue(Queue { database: database.clone(), .. }),
            "files" => Request::Bucket(Bucket { .. }),
            "media" => Request::Bucket(Bucket { name: Some(Name::try_new(key)?), .. }),
            _ => Request::Postgres(Postgres { .. }),
        };
        Ok((Key::try_new(key)?, request))
    });
    let called = calls.iter().map(|&key| Ok((Key::try_new(key)?, Request::Process(format!("app:{key}/process:web").parse()?))));
    let web = Process { port: u16::try_from(3000 + index).ok().and_then(NonZero::new), ..Process::default() };
    let tasks = tasks.iter().map(|(task, run)| Ok((Name::try_new(*task)?, Process { run: run.clone(), ..Process::default() })));
    let source = Source::Base(Base::Node(format!("apps/{name}").parse()?));
    Ok(App {
        id: Id::parse_name(name)?,
        source,
        resources: owned.chain(called).chain(mail.map(|mail| Ok((Key::try_new("mail")?, mail)))).collect::<Result<_, InvalidValue>>()?,
        processes: iter::once(Ok((Name::try_new("web")?, web))).chain(tasks).collect::<Result<_, InvalidValue>>()?,
        ..
    })
}

fn environment(definitions: &[AppDefinition], count: usize, servers: &[Option<Vec<&str>>; 3], features: &[Feature]) -> Result<Environment, Box<dyn core::error::Error>> {
    let web = |definition: &AppDefinition| format!("app:{}/process:web", definition.name).parse::<Address>();
    let has = |feature| features.contains(&feature);
    let ids = MACHINES.iter().take(count).map(|name| Id::parse_name(name)).collect::<Result<Vec<Id<{ Kind::Machine }>>, _>>()?;
    let machines = ids.iter().map(|id| {
        let host = Host::try_new(format!("{}.example.net", id.name()))?;
        Ok(Machine { id: id.clone(), capacity: Capacity::Ssh(Ssh { host, .. }), .. })
    });
    let declared =
        [("primary", ResourceKind::Postgres), ("fast", ResourceKind::Cache), ("store", ResourceKind::Bucket)].into_iter().zip(servers).filter_map(|(server, apps)| Some((server, apps.as_ref()?)));
    let instances = declared.map(|((name, service), apps)| {
        let addresses = apps.iter().map(|app| format!("app:{app}").parse::<Address>()).collect::<Result<Vec<_>, _>>()?;
        Ok(Instance { service, id: Id::parse_name(name)?, serves: NEVec::try_from_vec(addresses), .. })
    });
    let instances = instances.collect::<Result<Vec<_>, InvalidValue>>()?;
    let copied = definitions.iter().map(|definition| Ok(Place { workload: Workload::Declared(web(definition)?), replicas: Replicas::Count(definition.copies), .. }));
    let pinned = instances
        .iter()
        .zip(ids.last())
        .filter(|_| has(Feature::PinnedInstance))
        .map(|(instance, machine)| Ok(Place { workload: Workload::from(&instance.id), on: Some(ComputeTargets::Machines(nev![machine.clone().into()])), .. }));
    let place = copied.chain(pinned).collect::<Result<_, InvalidValue>>()?;
    let routes = definitions.iter().enumerate().map(|(index, definition)| {
        let subdomain = (index > 0).then(|| Subdomain::try_new(definition.name)).transpose()?;
        Ok(Route { target: Target::Declared(web(definition)?), subdomain, .. })
    });
    let zone = Zone { id: "zone:example.com".parse()?, at: cloudflare::Zone { account: None }, credential: None, origin: Origin::Create, options: ResourceOptions::default() };
    let office = Subnet { cidr: "10.30.1.0/24".parse()?, machines: ids.iter().cloned().map(MachineReference::from).collect(), .. };
    let search = Container { id: Id::parse_name("search")?, image: "busybox:1.37.0".parse()?, keep: Lifecycle::default(), logs: Logs::default(), on: (), .. };
    let agent = Daemon { id: Id::parse_name("agent")?, command: CommandLine { program: "agent".parse()?, arguments: Vec::new() }, scope: None, keep: Supervision::default(), on: (), .. };
    Ok(Environment {
        id: Id::parse_name("production")?,
        machines: machines.collect::<Result<_, InvalidValue>>()?,
        networks: vec![Vpc { id: Id::parse_name("office")?, blocks: nev!["10.30.0.0/16".parse()?], subnets: vec![office], .. }],
        instances,
        place,
        zone: has(Feature::Ingress).then_some(DnsZone::Cloudflare(zone)),
        routes: if has(Feature::Ingress) { routes.collect::<Result<_, InvalidValue>>()? } else { Vec::new() },
        ingress: ids.into_iter().next().filter(|_| has(Feature::Ingress)).map(|machine| Ingress { entrances: nev![machine.into()], .. }),
        containers: has(Feature::Programs).then_some(search).into_iter().collect(),
        daemons: has(Feature::Programs).then_some(agent).into_iter().collect(),
        ..
    })
}
