use core::error::Error;
use core::num::NonZero;
use core::{fmt, iter};
use std::path::PathBuf;

use nonempty_collections::{NEVec, nev};
use proptest::array::uniform3;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{select, subsequence};
use zirbana::app::App;
use zirbana::app::process::{Process, Supervision, Trigger};
use zirbana::app::source::{Base, Package, Source};
use zirbana::container::Container;
use zirbana::daemon::{CommandLine, Daemon};
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::hosting::{HostedService, Instance, Place, Replicas, ResourceKind, Workload};
use zirbana::machine::{Capacity, Machine, Ssh};
use zirbana::names::{Domain, Folder, Host, Key, Name, UserName};
use zirbana::network::{Subnet, Vpc};
use zirbana::project::Document;
use zirbana::provider::{DnsZone, Zone, cloudflare};
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions};
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::{Queue, Receive};
use zirbana::resource::stream::Stream;
use zirbana::resource::{KeySpace, Request};
use zirbana::route::{Ingress, Route, Target};
use zirbana_placement::scheduling::{Evidence, FailureDomain, Limits, Price};

use crate::solutions::observed;

// --- [VALUES] --------------------------------------------------------------------------

const APPS: [&str; 4] = ["api", "blog", "desk", "shop"];

const MACHINES: [&str; 3] = ["box", "far", "web"];

const PARTS: [Part; 4] = [Part::Ingress, Part::ObjectSupplier, Part::PinnedServers, Part::Programs];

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
struct Member {
    name: &'static str,
    requests: Vec<&'static str>,
    calls: Vec<&'static str>,
    tasks: Vec<&'static str>,
    copies: NonZero<u16>,
    sends: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Ingress,
    ObjectSupplier,
    PinnedServers,
    Programs,
}

#[derive(Debug, Clone)]
struct Surroundings {
    machines: usize,
    receiver: Option<usize>,
    servers: [Option<Vec<&'static str>>; 3],
    parts: Vec<Part>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn backends() -> impl Strategy<Value = Backend> {
    let requested = (subsequence(&REQUESTS[..], 0..=REQUESTS.len()), uniform3(any::<bool>()), subsequence(&["migrate", "work"][..], 0..=2), 1_u16..=3, any::<bool>());
    vec(requested, 1..=APPS.len()).prop_flat_map(|drawn| {
        let members = APPS.into_iter().enumerate().zip(drawn).map(|((index, name), (requests, calls, tasks, copies, sends))| {
            let calls = APPS.into_iter().take(index).zip(calls).filter_map(|(app, called)| called.then_some(app)).collect();
            Member { name, requests, calls, tasks, copies: NonZero::new(copies).unwrap_or(NonZero::<u16>::MIN), sends }
        });
        let members = members.collect::<Vec<_>>();
        let names = members.iter().map(|member| member.name).collect::<Vec<_>>();
        let server = option::of(subsequence(names, 0..=members.len()));
        let surroundings = (1..=MACHINES.len(), option::of(0..members.len()), uniform3(server), subsequence(&PARTS[..], 0..=PARTS.len()));
        surroundings.prop_map(move |(machines, receiver, servers, parts)| {
            #[expect(clippy::expect_used, reason = "Each draw names what the same draw declares")]
            backend(&members, &Surroundings { machines, receiver, servers, parts }).expect("a drawn backend compiles")
        })
    })
}

pub fn partly_read() -> impl Strategy<Value = (Backend, Evidence)> {
    backends().prop_flat_map(|backend| {
        let price = (0_i64..=5).prop_map(|rate| Price { currency: "EUR".to_owned(), per_second: rate.into() });
        let domain = select(vec!["fra1", "nyc3"]).prop_map(|location| FailureDomain { provider: "aws".to_owned(), location: location.to_owned() });
        let observed_facts = (vec(weighted(0.7), 5), option::of(price), option::of(domain));
        let machines = vec(observed_facts, backend.environment.machines.len());
        (Just(backend), machines).prop_map(|(backend, machines)| {
            let mut evidence = observed(&backend.environment);
            for ((name, limits), (read, cost, failure_domain)) in evidence.machines.iter_mut().zip(machines) {
                let is_read = |fact: usize| read.get(fact) == Some(&true);
                *limits = Limits {
                    cpus: limits.cpus.filter(|_| is_read(0)),
                    memory_bytes: limits.memory_bytes.filter(|_| is_read(1)),
                    gpus: limits.gpus.filter(|_| is_read(2)),
                    disk_bytes: limits.disk_bytes.filter(|_| is_read(3)),
                    failure_domain,
                    cost,
                    ..limits.clone()
                };
                evidence.addresses.retain(|machine, _| machine != name || is_read(4));
            }
            (backend, evidence)
        })
    })
}

fn backend(members: &[Member], stated: &Surroundings) -> Result<Backend, Box<dyn Error>> {
    let apps = members.iter().enumerate().map(|(index, member)| app(index, member, stated.receiver)).collect::<Result<_, _>>()?;
    let hosted = stated.parts.contains(&Part::ObjectSupplier).then_some(HostedService::CloudflareR2 {}).into_iter().collect();
    let environment = environment(members, stated)?;
    let document = Document { apps, hosted, environments: vec![environment.clone()], ..Document::new(Name::try_new("studio")?) };
    Ok(Backend { document: document.compile()?.into_document(), environment })
}

fn app(index: usize, member: &Member, receiver: Option<usize>) -> Result<App, InvalidValue> {
    let Member { name, requests, calls, tasks, sends, .. } = member;
    let database = requests.iter().find(|key| matches!(**key, "audit" | "db")).copied().map(Key::try_new).transpose()?;
    let mail = Queue { name: Some(Name::try_new("mail")?), .. };
    let mail = match receiver {
        Some(receiver) if receiver == index => Some(Request::Receive(Receive { queue: mail, database: database.clone() })),
        Some(_) if *sends => Some(Request::Queue(Queue { database: database.clone(), ..mail })),
        _ => None,
    };
    let owned = requests.iter().map(|&key| {
        let request = match key {
            "cache" => Request::Cache(KeySpace::default()),
            "sessions" => Request::Kv(KeySpace::default()),
            "events" => Request::Stream(Stream { database: database.clone(), .. }),
            "jobs" => Request::Queue(Queue { database: database.clone(), .. }),
            "files" => Request::Bucket(Bucket { .. }),
            "media" => Request::Bucket(Bucket { name: Some(Name::try_new(key)?), .. }),
            _ => Request::Postgres(Postgres { .. }),
        };
        Ok((Key::try_new(key)?, request))
    });
    let called = calls.iter().map(|&key| Ok((Key::try_new(key)?, Request::Process(format!("app:{key}/process:web").parse()?))));
    let web = Process { port: u16::try_from(3000 + index).ok().and_then(NonZero::new), .. };
    let tasks = tasks.iter().map(|&task| Ok((Name::try_new(task)?, Process { run: if task == "migrate" { Trigger::Release } else { Trigger::Continuous }, .. })));
    let source = Source::Base(Base::Node(Package { path: Folder::try_new(PathBuf::from(format!("apps/{name}")))?, .. }));
    Ok(App {
        resources: owned.chain(called).chain(mail.map(|mail| Ok((Key::try_new("mail")?, mail)))).collect::<Result<_, InvalidValue>>()?,
        processes: iter::once(Ok((Name::try_new("web")?, web))).chain(tasks).collect::<Result<_, InvalidValue>>()?,
        ..App::new(Id::parse_name(name)?, source)
    })
}

fn environment(members: &[Member], stated: &Surroundings) -> Result<Environment, Box<dyn Error>> {
    let web = |member: &Member| format!("app:{}/process:web", member.name).parse::<Address>();
    let has = |part| stated.parts.contains(&part);
    let ids = MACHINES.iter().take(stated.machines).map(|name| Id::parse_name(name)).collect::<Result<Vec<Id<{ Kind::Machine }>>, _>>()?;
    let machines = ids.iter().map(|id| {
        let ssh = Ssh { host: Host::try_new(format!("{}.example.net", id.name()))?, user: UserName::default(), port: Ssh::default_port() };
        Ok(Machine::new(id.clone(), Capacity::Ssh(ssh)))
    });
    let declared = [("primary", ResourceKind::Postgres), ("fast", ResourceKind::Cache), ("store", ResourceKind::Bucket)]
        .into_iter()
        .zip(&stated.servers)
        .filter_map(|(server, apps)| Some((server, apps.as_ref()?)));
    let instances = declared.map(|((name, service), apps)| {
        let serves = apps.iter().map(|app| format!("app:{app}").parse::<Address>()).collect::<Result<Vec<_>, _>>()?;
        Ok(Instance { service, id: Id::parse_name(name)?, serves: NEVec::try_from_vec(serves), .. })
    });
    let instances = instances.collect::<Result<Vec<_>, InvalidValue>>()?;
    let copied = members.iter().map(|member| Ok(Place { workload: Workload::Declared(web(member)?), replicas: Replicas::Count(member.copies), .. }));
    let pinned =
        instances.iter().zip(ids.last()).filter(|_| has(Part::PinnedServers)).map(|(instance, machine)| Ok(Place { workload: Workload::from(&instance.id), on: Some(nev![machine.clone()]), .. }));
    let place = copied.chain(pinned).collect::<Result<_, InvalidValue>>()?;
    let routes = members.iter().enumerate().map(|(index, member)| {
        let subdomain = (index > 0).then(|| Domain::try_new(member.name)).transpose()?;
        Ok(Route { target: Target::Declared(web(member)?), subdomain, .. })
    });
    let zone = Zone { id: "zone:example.com".parse()?, at: cloudflare::Zone { account: None }, credential: None, origin: Origin::Create, options: ResourceOptions::default() };
    let office = Subnet { cidr: "10.30.1.0/24".parse()?, machines: ids.clone(), origin: Origin::Create, options: ResourceOptions::default(), .. };
    let search = Container { id: Id::parse_name("search")?, image: "busybox:1.37.0".parse()?, keep: Supervision::default(), on: (), .. };
    let agent = Daemon { id: Id::parse_name("agent")?, command: CommandLine { program: "agent".parse()?, arguments: Vec::new() }, scope: None, keep: Supervision::default(), on: (), .. };
    Ok(Environment {
        machines: machines.collect::<Result<_, InvalidValue>>()?,
        networks: vec![Vpc { id: Id::parse_name("office")?, blocks: nev!["10.30.0.0/16".parse()?], subnets: vec![office], origin: Origin::Create, options: ResourceOptions::default(), .. }],
        instances,
        place,
        zone: has(Part::Ingress).then_some(DnsZone::Cloudflare(zone)),
        routes: if has(Part::Ingress) { routes.collect::<Result<_, InvalidValue>>()? } else { Vec::new() },
        ingress: ids.into_iter().next().filter(|_| has(Part::Ingress)).map(|machine| Ingress { machine, .. }),
        containers: has(Part::Programs).then_some(search).into_iter().collect(),
        daemons: has(Part::Programs).then_some(agent).into_iter().collect(),
        ..Environment::new(Id::parse_name("production")?)
    })
}
