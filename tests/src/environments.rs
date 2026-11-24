//! Shapes of an environment: its machines, its rows, and the containers, daemons, and instances it holds decode into the model unchanged, and what a document alone breaks is refused
//! as the relation it breaks, naming its subjects.
//!
//! The interface these tests read:
//! - `zirbana_types::Kind` holds `Machine`, `Environment`, and `Instance` (decisions [141], [143]); `Domain` and `Host` keep text as written and refuse it as
//!   `Refusal::Value { rule: Rule::Domain | Rule::Host, found }` (decisions [142], [186]); `ZoneId { pub domain: Domain }` is a zone's identity (decision [374]), its grammar
//!   tested by `tests/src/vendors.rs`; `ProcessReference { app: Id<App>, process: Name }` names a process (decision [150])
//! - `zirbana_document::Environment` holds `id`, `machines: Vec<Machine>`, `on: Option<Id<Machine>>`, `hosting: Option<Hosting>`, `scheduling: Option<Scheduling>`,
//!   `servers: Option<NEVec<Id<Machine>>>`, `instances: Vec<Instance>`, `apps: Option<NEVec<Id<App>>>`, `place: Vec<Place>`, `routes: Vec<Route>`, `settings: Vec<Set>`,
//!   `containers: Vec<Container>`, and `daemons: Vec<Daemon>`, beside the vendors slice's `forms`, `members`, and `backup` (decisions [147], [156], [167], [373])
//! - `Hosting` of `SelfHosted` (`self`) and `Vendor`, and `Scheduling` of `Machine` and `Cluster` (decision [156])
//! - `Machine { id, capacity: Capacity }`, with `Capacity::Ssh(Ssh { host: Host, user: Option<String> })` beside the vendors slice's forms (decisions [148], [186])
//! - `Instance { part: Part, id: Id<Instance>, on, major: Option<NonZero<u16>>, serves: Option<NEVec<Serve>>, keep: Keep }`, `Part` of `Postgres`, `Bucket`, `Cache`, and
//!   `Stream`, and `Serve` of `App(Id<App>)` and `Shared(Name)` (decisions [153], [171] to [174], [371], [373])
//! - `Place { process: ProcessReference, machine: Id<Machine> }`, `Route { zone: ZoneId, target: Target, host: Option<Domain>, path: Option<HttpPath> }`, `Target` of
//!   `Process(ProcessReference)` and `Container(Id<Container>)`, and `Set { app: Id<App>, values: BTreeMap<Key, String> }` (decisions [146], [150] to [152], [176])
//! - `Container` holds `port: Option<NonZero<u16>>`, and `Container` and `Daemon` hold `on: Option<Id<Machine>>` (decisions [154], [196]); a daemon's `scope` is absent
//!   where unstated, since a machine gives it `'system'` and `local` gives it `'user'` (section 08.3)
//! - An environment named `local` is refused at `environments[<i>].id` (decision [145])
//! - `Subject` holds `Account`, `Zone(ZoneId)`, `Process(ProcessReference)`, and `Row(Box<Row>)`, a row by the fields that make it (decision [146]): `Route { zone, host, path }` by the address
//!   it answers, `Place { process, machine }`, and `Set { app }`
//! - `Field` holds `Servers`, `Machines`, `Capacity`, `Store`, `Backup`, `Target`, and `Value(Key)`, and `By` holds `Unclustered` (a stated `'machine'`), `NoStore` and
//!   `NoSecrets` (`account` stating neither), `Port` (a target stating no `port`), and `Secret` (a secret a set row or a build's `env` names)
//!
//! Rules read only under a stated `'cluster'` wait for the cluster step (decisions [155], [158], [159]), and no test here reads one. A daemon's program holding `/` past
//! its first character (decision [383]) has no test here: its refusal at `command[0]` needs a typed program in place of the argument list `Command`.

use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use proptest::arbitrary::any;
use proptest::collection::vec as list;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{
    Binary, Capacity, Container, Daemon, Document, DocumentError, Environment, Hosting, Instance, Limits, Logs, Machine, Part, Place, Route, Scheduling, Serve, Set, Ssh, Target, decoded,
};
use zirbana_types::{
    By, Domain, Duration, Field, Host, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Lifetime, Name, Owner, ProcessReference, Ready, Refusal, Restart, Row, Rule, Size, Stop, Subject, ZoneId,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Apps an environment of these tests names: `portfolio` states a process `web` with a port, a process `work` without one, a plain setting, and a secret, and `docs` states no process.
const APPS: &str = r#"[
    {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"uploads":{"queue":{"name":"uploads"}}},
     "settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000},"work":{}}},
    {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}}
]"#;

/// Secret store of an account, in the form the vendors slice prints.
const SECRETS: &str = r#"{"doppler.project":{"name":"tools"}}"#;

/// Store of an account, in the form the vendors slice prints.
const STORE: &str = r#"{"backblaze.b2":{"bucket":"tools-state"}}"#;

/// An account of zones `example.com` and `example.org`, a secret store, and a store, in the forms the vendors slice prints.
const ACCOUNT: &str = r#"{
    "zones":[{"cloudflare.zone":{"id":"zone:example.com"}},{"cloudflare.zone":{"id":"zone:example.org"}}],
    "secrets":{"doppler.project":{"name":"tools"}},
    "store":{"backblaze.b2":{"bucket":"tools-state"}}
}"#;

/// One environment `production` that states nothing but its identity.
const BARE: &str = r#"[{"id":"environment:production"}]"#;

/// Owned machines a row writes as `@<name>`, each held whole where it is written.
const MACHINES: [(&str, &str); 6] = [
    ("@web", r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#),
    ("@box", r#"{"id":"machine:box","capacity":{"ssh":{"host":"box.example.com","user":"deploy"}}}"#),
    ("@far", r#"{"id":"machine:far","capacity":{"ssh":{"host":"203.0.113.9"}}}"#),
    ("@one", r#"{"id":"machine:one","capacity":{"ssh":{"host":"10.0.0.1"}}}"#),
    ("@two", r#"{"id":"machine:two","capacity":{"ssh":{"host":"10.0.0.2"}}}"#),
    ("@three", r#"{"id":"machine:three","capacity":{"ssh":{"host":"10.0.0.3"}}}"#),
];

/// A document of `APPS` with this account, this `local`, and these environments, each `@<name>` written as its machine.
fn document(account: Option<&str>, local: Option<&str>, environments: &str) -> String {
    let environments = MACHINES.iter().fold(environments.to_owned(), |text, (token, machine)| text.replace(token, machine));
    let account = account.map_or_default(|account| format!(r#""account":{account},"#));
    let local = local.map_or_default(|local| format!(r#""local":{local},"#));
    format!(r#"{{"schema":"{VERSION}","backend":"tools",{account}{local}"apps":{APPS},"environments":{environments}}}"#)
}

/// One environment `production` holding these fields, or its identity alone where they are empty.
fn production(fields: &str) -> String { if fields.is_empty() { BARE.to_owned() } else { format!(r#"[{{"id":"environment:production",{fields}}}]"#) } }

/// The path of the field a document of this account, `local`, and environments is refused at, or what it decoded into.
fn refused_at(account: Option<&str>, local: Option<&str>, environments: &str) -> Result<Document, String> {
    decoded(document(account, local, environments).as_bytes()).map_err(|error| match error {
        DocumentError::Shape(source) => source.path().to_string(),
        DocumentError::Rules(refusals) => format!("no field, and rules across fields: {refusals:?}"),
    })
}

/// The path of the field a document of `ACCOUNT` and these environments is refused at, or what it decoded into.
fn fault(environments: &str) -> Result<Document, String> { refused_at(Some(ACCOUNT), None, environments) }

/// The one environment of a document whose environment `production` holds these fields.
fn stated(fields: &str) -> Result<Environment, String> { fault(&production(fields))?.environments.into_iter().next().ok_or_else(|| "no environment".to_owned()) }

/// Each rule across fields a document of this account, `local`, and environments breaks, or `None` when it breaks none.
fn broken_under(account: Option<&str>, local: Option<&str>, environments: &str) -> Result<Option<NEVec<Refusal>>, Box<dyn core::error::Error>> {
    match decoded(document(account, local, environments).as_bytes()) {
        Ok(_) => Ok(None),
        Err(DocumentError::Rules(refusals)) => Ok(Some(refusals)),
        Err(DocumentError::Shape(source)) => Err(source.into()),
    }
}

/// Each rule across fields a document of `ACCOUNT` and these environments breaks, or `None` when it breaks none.
fn broken(environments: &str) -> Result<Option<NEVec<Refusal>>, Box<dyn core::error::Error>> { broken_under(Some(ACCOUNT), None, environments) }

/// Asserts that `got` holds each refusal of `want` and no other, in any order, where `want` holds no refusal twice.
#[track_caller]
fn assert_refusals(got: Option<NEVec<Refusal>>, want: &[Refusal], input: &str) {
    let got = got.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "{input}\n  got:  {got:?}\n  want: {want:?}");
}

/// The one environment of a golden document, with `<version>` written as the engine's.
fn golden(document: &str) -> Result<Environment, Box<dyn core::error::Error>> {
    <[Environment; 1]>::try_from(decoded(document.replace("<version>", VERSION).as_bytes())?.environments)
        .map(|[environment]| environment)
        .map_err(|environments| format!("one environment, where the document holds {}", environments.len()).into())
}

/// Identity of an environment by its name.
fn environment_named(name: &str) -> Result<Id<{ Kind::Environment }>, Refusal> { Name::try_new(name).map(|name| Id { name }) }

/// Identity of a machine by its name.
fn machine(name: &str) -> Result<Id<{ Kind::Machine }>, Refusal> { Name::try_new(name).map(|name| Id { name }) }

/// Identity of an app by its name.
fn app(name: &str) -> Result<Id<{ Kind::App }>, Refusal> { Name::try_new(name).map(|name| Id { name }) }

/// A process of an app, by the app's name and its own.
fn process(app_name: &str, process: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: app(app_name)?, process: Name::try_new(process)? }) }

/// A process of `portfolio` by its name.
fn portfolio(name: &str) -> Result<ProcessReference, Refusal> { process("portfolio", name) }

/// A zone by its domain.
fn zone(domain: &str) -> Result<ZoneId, Refusal> { Domain::try_new(domain).map(|domain| ZoneId { domain }) }

/// A thing a document declares, as a refusal names it.
fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Name::try_new(name).map(|name| Subject::Thing { kind, name }) }

/// The environment `production`, as a refusal names it.
fn in_production() -> Result<Subject, Refusal> { thing(Kind::Environment, "production") }

/// A route by the address it answers: its zone, its host, and its path.
fn address(domain: &str, host: Option<&str>, path: Option<&str>) -> Result<Subject, Refusal> {
    Ok(Subject::from(Row::Route { zone: zone(domain)?, host: host.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()? }))
}

/// A subject naming another its scope does not hold.
fn unresolved(subject: Subject, names: Subject, within: Subject) -> Refusal { Refusal::Unresolved { subject, names, within: Box::new(within) } }

/// What `account` lacks when a vendor value or an owned machine needs its secret store.
fn without_secrets(subject: Subject, field: Field) -> Refusal { Refusal::Unhonored { subject, field, by: By::NoSecrets } }

// --- [GOLDEN]

/// An environment of this name that states nothing else, each field absent or empty where its writer left it out.
fn bare(name: &str) -> Result<Environment, Refusal> {
    Ok(Environment {
        id: environment_named(name)?,
        machines: Vec::new(),
        on: None,
        hosting: None,
        scheduling: None,
        servers: None,
        forms: Vec::new(),
        members: Vec::new(),
        backup: None,
        instances: Vec::new(),
        apps: None,
        place: Vec::new(),
        routes: Vec::new(),
        settings: Vec::new(),
        containers: Vec::new(),
        daemons: Vec::new(),
    })
}

#[test]
fn environment_of_identity_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-bare/document.json"))?;
    assert_eq!(environment, bare("production")?, "decisions [99], [141], [156], [166], and [373]: `environment:` and its name, no default written, and no row");
    Ok(())
}

#[test]
fn owned_machine_of_host_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-owned/document.json"))?;
    let machines = vec![Machine { id: machine("box")?, capacity: Capacity::Ssh(Ssh { host: Host::try_new("203.0.113.7")?, user: None }) }];
    assert_eq!(environment, Environment { machines, ..bare("home")? }, "decisions [148] and [186]: identity and capacity, `user` and `on` absent where the resolver applies its own");
    Ok(())
}

#[test]
fn production_machines_and_placement_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-production/document.json"))?;
    let owned = |name: &str, host: &str, user: &str| -> Result<Machine, Refusal> {
        Ok(Machine { id: machine(name)?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: Some(user.to_owned()) }) })
    };
    assert_eq!(environment.id, environment_named("production")?, "decision [141]: `environment:` and its name");
    assert_eq!(environment.machines, vec![owned("web", "203.0.113.7", "deploy")?, owned("box", "box.example.com", "ops")?], "decision [147]: each machine whole in `machines`");
    assert_eq!((environment.on, environment.servers), (Some(machine("web")?), None), "decision [147]: `on` holds an identity");
    assert_eq!((environment.hosting, environment.scheduling), (Some(Hosting::Vendor), Some(Scheduling::Machine)), "decision [156]: each word as stated");
    assert_eq!(environment.apps, Some(nev![app("portfolio")?, app("resize")?]), "decision [167]: `apps` narrows to a list of at least one");
    assert_eq!(environment.place, vec![Place { process: portfolio("work")?, machine: machine("box")? }], "decision [150]: a process by its app and its name");
    Ok(())
}

#[test]
fn production_instances_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-production/document.json"))?;
    let want = vec![
        Instance {
            part: Part::Postgres,
            id: Id { name: Name::try_new("main")? },
            on: Some(machine("box")?),
            major: NonZero::new(19),
            serves: None,
            keep: Keep { stop: Stop { signal: None, within: Duration::try_from(1.minute())? }, ..Keep::default() },
        },
        Instance {
            part: Part::Postgres,
            id: Id { name: Name::try_new("jobs")? },
            on: None,
            major: None,
            serves: Some(nev![Serve::App(app("resize")?), Serve::Shared(Name::try_new("uploads")?)]),
            keep: Keep::default(),
        },
    ];
    assert_eq!(environment.instances, want, "decisions [143], [153], [172], [173], and [373]: part by its word, `instance:` and its name, and `serves` of apps and named requests");
    Ok(())
}

#[test]
fn production_routes_and_settings_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-production/document.json"))?;
    let want = vec![
        Route { zone: zone("example.com")?, target: Target::Process(portfolio("web")?), host: None, path: None },
        Route { zone: zone("example.com")?, target: Target::Container(Id { name: Name::try_new("search")? }), host: Some(Domain::try_new("search")?), path: None },
        Route { zone: zone("example.org")?, target: Target::Process(portfolio("web")?), host: Some(Domain::try_new("www.app")?), path: Some(HttpPath::try_new("/portfolio")?) },
    ];
    assert_eq!(environment.routes, want, "decisions [151], [176], [177], and [374]: a zone, a process or a container, and a host and path as stated");
    let values = BTreeMap::from([(Key::try_new("logLevel")?, "warn".to_owned())]);
    assert_eq!(environment.settings, vec![Set { app: app("portfolio")?, values }], "decision [152]: text by setting key");
    Ok(())
}

#[test]
fn production_containers_and_daemons_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-production/document.json"))?;
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: None,
        env: BTreeMap::new(),
        lifetime: Lifetime::Stable,
        keep: Keep { restart: Some(Restart::Always), ready: Some(Ready::Http(HttpProbe { http: Http { port: None, path: HttpPath::try_new("/health")? }, .. })), ..Keep::default() },
        port: NonZero::new(8080),
        on: Some(machine("box")?),
    };
    assert_eq!(environment.containers, vec![search], "decisions [154], [196], and [386]: `on` and `port` of a container, its lifetime left out at its type's own");
    let [exporter] = <[Daemon; 1]>::try_from(environment.daemons).map_err(|daemons| format!("one daemon, where the environment holds {}", daemons.len()))?;
    let want = Daemon {
        id: Id { name: Name::try_new("exporter")? },
        command: nev!["exporter".to_owned()],
        binary: Binary::File("./bin/exporter".to_owned()),
        scope: None,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: Limits { memory: None, cpus: None, files: None },
        after: Vec::new(),
        logs: Logs { max: Size(NonZero::new(50_000_000).ok_or("50 MB is above zero")?) },
        keep: Keep {
            restart: Some(Restart::Always),
            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: Duration::try_from(30.seconds())? })),
            ..Keep::default()
        },
        on: Some(machine("box")?),
    };
    assert_eq!(exporter, want, "decision [154]: `on` of a daemon, the second sketch of `SHAPE.md` section 03.4, its scope left to its environment, logs rotating at 50 MB unless stated");
    Ok(())
}

#[test]
fn fleet_under_a_cluster_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-fleet/document.json"))?;
    let owned = |name: &str, host: &str, user: Option<&str>| -> Result<Machine, Refusal> {
        Ok(Machine { id: machine(name)?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: user.map(str::to_owned) }) })
    };
    assert_eq!(environment.id, environment_named("fleet")?, "decision [141]: `environment:` and its name");
    let machines = vec![owned("one", "10.0.0.1", None)?, owned("two", "two.fleet.example", Some("ops"))?, owned("three", "2001:db8::3", None)?];
    assert_eq!((environment.machines, environment.on, environment.servers), (machines, None, Some(nev![machine("one")?])), "decisions [147] and [373]: `servers` holds identities");
    assert_eq!((environment.hosting, environment.scheduling), (Some(Hosting::SelfHosted), Some(Scheduling::Cluster)), "decision [156]: the shape holds `'cluster'`");
    let sessions = Instance { part: Part::Cache, id: Id { name: Name::try_new("sessions")? }, on: Some(machine("two")?), major: None, serves: None, keep: Keep::default() };
    assert_eq!(environment.instances, vec![sessions], "decision [173]: a part by its request word");
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: None,
        env: BTreeMap::new(),
        lifetime: Lifetime::Stable,
        keep: Keep::default(),
        port: NonZero::new(7700),
        on: Some(machine("two")?),
    };
    assert_eq!(environment.containers, vec![search], "decision [154]: `on` of a container, a required node under a cluster");
    let placed_on = environment.daemons.into_iter().map(|daemon| (daemon.id, daemon.binary, daemon.keep, daemon.on)).collect::<Vec<_>>();
    let want = vec![(Id { name: Name::try_new("exporter")? }, Binary::Present, Keep::default(), Some(machine("three")?))];
    assert_eq!(placed_on, want, "decision [155]: a daemon under a cluster names its node, its binary present on its host when unstated");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::own(r#""hosting":"self""#, Hosting::SelfHosted)]
#[case::vendor(r#""hosting":"vendor""#, Hosting::Vendor)]
#[case::unstated("")]
fn hosting_decodes_as_written(#[case] fields: &str, #[case(opt)] want: Option<Hosting>) -> Result<(), String> {
    assert_eq!(stated(fields)?.hosting, want, "decision [156]: absent when unstated, where the resolver applies `'self'`: {fields:?}");
    Ok(())
}

#[rstest]
#[case::machine(r#""scheduling":"machine""#, Scheduling::Machine)]
#[case::cluster(r#""scheduling":"cluster""#, Scheduling::Cluster)]
#[case::unstated("")]
fn scheduling_decodes_as_written(#[case] fields: &str, #[case(opt)] want: Option<Scheduling>) -> Result<(), String> {
    assert_eq!(stated(fields)?.scheduling, want, "decision [156]: absent when unstated, where the resolver applies `'machine'`: {fields:?}");
    Ok(())
}

#[rstest]
#[case::machines(r#""machines":[]"#)]
#[case::instances(r#""instances":[]"#)]
#[case::place(r#""place":[]"#)]
#[case::routes(r#""routes":[]"#)]
#[case::settings(r#""settings":[]"#)]
#[case::containers(r#""containers":[]"#)]
#[case::daemons(r#""daemons":[]"#)]
fn empty_list_decodes_as_that_list_left_out(#[case] fields: &str) -> Result<(), String> {
    assert_eq!(fault(&production(fields))?.environments, fault(BARE)?.environments, "decisions [166] and [373]: an empty list equals one left out where both mean none: {fields}");
    Ok(())
}

#[rstest]
#[case::lowest(1)]
#[case::highest(65_535)]
fn instance_major_decodes_as_written(#[case] major: u16) -> Result<(), String> {
    let majors = stated(&format!(r#""instances":[{{"part":"postgres","id":"instance:main","major":{major}}}]"#))?.instances.into_iter().map(|instance| instance.major).collect::<Vec<_>>();
    assert_eq!(majors, vec![NonZero::new(major)], "decision [174]: a whole number from 1 to 65535: {major}");
    Ok(())
}

#[rstest]
#[case::address_of_four_numbers(r#"{"host":"203.0.113.7"}"#, "203.0.113.7")]
#[case::address_of_ipv6(r#"{"host":"2001:db8::7"}"#, "2001:db8::7")]
#[case::host_name_and_user(r#"{"host":"box.example.com","user":"deploy"}"#, "box.example.com", "deploy")]
#[case::host_name_of_one_label(r#"{"host":"box"}"#, "box")]
#[case::label_opening_with_a_digit(r#"{"host":"1box.example.com"}"#, "1box.example.com")]
#[case::user_root_as_stated(r#"{"host":"box","user":"root"}"#, "box", "root")]
fn owned_machine_decodes_as_written(#[case] ssh: &str, #[case] host: &str, #[case(opt)] user: Option<&str>) -> Result<(), String> {
    let machines = stated(&format!(r#""machines":[{{"id":"machine:box","capacity":{{"ssh":{ssh}}}}}]"#))?.machines;
    let [Machine { id, capacity: Capacity::Ssh(Ssh { host: read, user: as_user }) }] = machines.as_slice() else { return Err(format!("one owned machine, where the environment holds {machines:?}")) };
    assert_eq!((id.name.as_ref(), read.as_ref(), as_user.as_deref()), ("box", host, user), "decision [186]: each field as written, ssh {ssh}");
    Ok(())
}

#[rstest]
#[case::postgres("postgres", Part::Postgres)]
#[case::bucket("bucket", Part::Bucket)]
#[case::cache("cache", Part::Cache)]
#[case::stream("stream", Part::Stream)]
fn instance_part_decodes_from_its_request_word(#[case] word: &str, #[case] want: Part) -> Result<(), String> {
    let parts = stated(&format!(r#""instances":[{{"part":"{word}","id":"instance:main"}}]"#))?.instances.into_iter().map(|instance| instance.part).collect::<Vec<_>>();
    assert_eq!(parts, vec![want], "decisions [173] and [371]: the request builder's word, {word}");
    Ok(())
}

#[rstest]
#[case::apex(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#)]
#[case::one_label(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www"}"#, "www")]
#[case::labels_under_the_zone(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"api.v2"}"#, "api.v2")]
#[case::label_opening_with_a_digit(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"2fa"}"#, "2fa")]
#[case::root_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/"}"#, _, "/")]
#[case::host_and_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www","path":"/shop"}"#, "www", "/shop")]
fn route_decodes_with_host_and_path_as_written(#[case] route: &str, #[case(opt)] host: Option<&str>, #[case(opt)] path: Option<&str>) -> Result<(), String> {
    let routes = stated(&format!(r#""routes":[{route}]"#))?.routes;
    let [Route { zone, target: Target::Process(ProcessReference { app, process }), host: read_host, path: read_path }] = routes.as_slice() else {
        return Err(format!("one route to a process, where {routes:?}"));
    };
    let read = (zone.domain.as_ref(), app.name.as_ref(), process.as_ref(), read_host.as_ref().map(AsRef::as_ref), read_path.as_ref().map(AsRef::as_ref));
    assert_eq!(read, ("example.com", "portfolio", "web", host, path), "decision [176]: each field as written, route {route}");
    Ok(())
}

#[rstest]
#[case::lowest_port(r#""port":1"#, 1)]
#[case::highest_port(r#""port":65535"#, 65_535)]
#[case::on_a_machine(r#""on":"machine:web""#, _, "web")]
fn container_of_an_environment_decodes_with_port_and_on_as_written(#[case] field: &str, #[case(opt)] port: Option<u16>, #[case(opt)] on: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""machines":[@web],"containers":[{{"id":"container:search","image":"<image>",{field}}}]"#);
    let placed = stated(&fields)?.containers.into_iter().map(|container| (container.port, container.on)).collect::<Vec<_>>();
    assert_eq!(placed, vec![(port.and_then(NonZero::new), on.map(machine).transpose()?)], "decisions [154] and [196]: {fields}");
    Ok(())
}

#[test]
fn container_of_local_decodes_with_its_port() -> Result<(), String> {
    let local = r#"{"containers":[{"id":"container:search","image":"<image>","port":7700}]}"#;
    let ports = refused_at(Some(ACCOUNT), Some(local), BARE)?.local.into_iter().flat_map(|local| local.containers).map(|container| container.port).collect::<Vec<_>>();
    assert_eq!(ports, vec![NonZero::new(7700)], "decision [196]: a container's port, which a `ready` probe naming no port uses: {local}");
    Ok(())
}

#[test]
fn apps_of_one_app_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(stated(r#""apps":["app:docs"]"#)?.apps, Some(nev![app("docs")?]), "decision [167]: a list of at least one");
    Ok(())
}

#[rstest]
#[case::local_and_a_letter("locale")]
#[case::local_after_a_word("nonlocal")]
fn environment_whose_name_holds_local_decodes_as_written(#[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let ids = fault(&format!(r#"[{{"id":"environment:{name}"}}]"#))?.environments.into_iter().map(|environment| environment.id).collect::<Vec<_>>();
    assert_eq!(ids, vec![environment_named(name)?], "decision [145]: the name `local` alone is refused");
    Ok(())
}

#[test]
fn environment_named_local_is_refused_by_the_identity_rule() {
    let id = "environment:local";
    assert_eq!(
        id.parse::<Id<{ Kind::Environment }>>(),
        Err(Refusal::Value { rule: Rule::Identity(Kind::Environment), found: id.to_owned() }),
        "decision [145]: an identity rule that leaves out `local`"
    );
}

#[rstest]
#[case::label_of_one_letter("a")]
#[case::labels_of_one_character("a.0.b.1.c.2")]
#[case::label_of_sixty_three(&format!("{}.example", "a".repeat(63)))]
#[case::second_label_of_sixty_three(&format!("example.{}", "a".repeat(63)))]
#[case::two_hundred_fifty_three_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)))]
#[case::digits_alone("203.0.113")]
#[case::inner_hyphens("a-b--c.example")]
fn domain_within_the_rule_is_kept_unchanged(#[case] domain: &str) -> Result<(), Refusal> {
    assert_eq!(Domain::try_new(domain)?.as_ref(), domain, "decision [142]: labels of 1 to 63 characters, 253 in all");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::label_of_sixty_four(&format!("{}.example", "a".repeat(64)))]
#[case::second_label_of_sixty_four(&format!("example.{}", "a".repeat(64)))]
#[case::two_hundred_fifty_four_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(62)))]
#[case::capital("Example.com")]
#[case::capital_in_the_second_label("shop.Example")]
#[case::underscore("my_shop.example")]
#[case::label_opening_with_a_hyphen("-shop.example")]
#[case::second_label_opening_with_a_hyphen("shop.-example")]
#[case::label_closing_with_a_hyphen("shop-.example")]
#[case::last_label_closing_with_a_hyphen("shop.example-")]
#[case::empty_label("shop..example")]
#[case::trailing_dot("shop.example.")]
#[case::leading_dot(".shop.example")]
#[case::space("shop example")]
#[case::non_ascii("shöp.example")]
fn domain_outside_the_rule_is_refused_as_written(#[case] domain: &str) {
    assert_eq!(Domain::try_new(domain).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }), "decision [142]: domain {domain:?}");
}

#[rstest]
#[case::address_of_four_numbers("203.0.113.7")]
#[case::address_of_ipv6("2001:db8::7")]
#[case::address_of_ipv6_holding_four_numbers("::ffff:203.0.113.7")]
#[case::address_of_ipv6_written_whole("2001:0db8:0000:0000:0000:0000:0000:0007")]
#[case::host_name("box.example.com")]
#[case::host_name_of_four_numbers_no_address_holds("999.7.8.9")]
#[case::host_name_of_one_label("box")]
#[case::host_name_of_one_letter("a")]
#[case::inner_hyphens("my-box.example.com")]
#[case::label_of_sixty_three(&format!("{}.example", "a".repeat(63)))]
#[case::two_hundred_fifty_three_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)))]
fn host_within_the_rule_is_kept_unchanged(#[case] host: &str) -> Result<(), Refusal> {
    assert_eq!(Host::try_new(host)?.as_ref(), host, "decision [186]: an IP address or a host name by the domain label rule");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::with_a_port("box.example.com:22")]
#[case::ipv6_in_brackets("[2001:db8::7]")]
#[case::ipv6_with_a_zone_index("fe80::1%eth0")]
#[case::ipv6_of_two_gaps("2001:db8:::1")]
#[case::capital("Box.example.com")]
#[case::underscore("box_1.example.com")]
#[case::label_opening_with_a_hyphen("-box.example.com")]
#[case::last_label_closing_with_a_hyphen("box.example.com-")]
#[case::space_after("box.example.com ")]
#[case::empty_label("box..example.com")]
#[case::trailing_dot("box.example.com.")]
#[case::label_of_sixty_four(&format!("{}.example", "a".repeat(64)))]
#[case::two_hundred_fifty_four_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(62)))]
#[case::user_before_the_host("deploy@box.example.com")]
#[case::scheme_before_the_host("ssh://box.example.com")]
fn host_outside_the_rule_is_refused_as_written(#[case] host: &str) {
    assert_eq!(Host::try_new(host).map(|_| ()), Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }), "decision [186]: host {host:?}");
}

#[rstest]
#[case::without_slash("shop")]
#[case::empty("")]
#[case::port_before_the_path(":8080/shop")]
#[case::space("/my shop")]
#[case::tab("/shop\t")]
#[case::line_break("/shop\n")]
fn route_path_outside_the_rule_is_refused_as_written(#[case] path: &str) {
    assert_eq!(HttpPath::try_new(path).map(|_| ()), Err(Refusal::Value { rule: Rule::Path, found: path.to_owned() }), "decision [176]: `/`, then no whitespace and no control character: {path:?}");
}

// --- [REFUSED]

#[rstest]
#[case::environments_as_a_map(r#"{"production":{}}"#, "environments")]
#[case::environment_without_identity(r#"[{"hosting":"self"}]"#, "environments[0]")]
#[case::environment_as_a_list(r#"[["environment:production",[],null,null,null,null,[],[],null,[],null,[],[],[],[],[]]]"#, "environments[0]")]
#[case::identity_of_another_kind(r#"[{"id":"machine:production"}]"#, "environments[0].id")]
#[case::identity_of_a_kind_no_document_declares(r#"[{"id":"region:production"}]"#, "environments[0].id")]
#[case::identity_without_its_kind(r#"[{"id":"production"}]"#, "environments[0].id")]
#[case::identity_with_a_refused_name(r#"[{"id":"environment:Production"}]"#, "environments[0].id")]
#[case::environment_named_local(r#"[{"id":"environment:production"},{"id":"environment:local"}]"#, "environments[1].id")]
#[case::second_environment_at_its_index(r#"[{"id":"environment:production"},{"id":"environment:staging","hosting":"hosted"}]"#, "environments[1].hosting")]
fn refused_environment_is_named_by_its_path(#[case] environments: &str, #[case] path: &str) {
    assert_eq!(fault(environments).map(|_| ()), Err(path.to_owned()), "decisions [141] and [145]: environments {environments}");
}

#[rstest]
#[case::field_an_environment_does_not_hold(r#""region":"fsn1""#, "environments[0].region")]
#[case::hosting_outside_its_words(r#""hosting":"hosted""#, "environments[0].hosting")]
#[case::hosting_capitalized(r#""hosting":"Self""#, "environments[0].hosting")]
#[case::hosting_as_a_tagged_word(r#""hosting":{"self":null}"#, "environments[0].hosting")]
#[case::hosting_as_the_index_of_its_word(r#""hosting":0"#, "environments[0].hosting")]
#[case::scheduling_outside_its_words(r#""scheduling":"kubernetes""#, "environments[0].scheduling")]
#[case::scheduling_capitalized(r#""scheduling":"Machine""#, "environments[0].scheduling")]
#[case::scheduling_as_a_tagged_word(r#""scheduling":{"machine":null}"#, "environments[0].scheduling")]
#[case::machine_by_identity_alone(r#""machines":["machine:web"]"#, "environments[0].machines[0]")]
#[case::on_holding_a_whole_machine(r#""machines":[@web],"on":@web"#, "environments[0].on")]
#[case::on_of_another_kind(r#""machines":[@web],"on":"container:web""#, "environments[0].on")]
#[case::on_as_a_list(r#""machines":[@web],"on":["machine:web"]"#, "environments[0].on")]
#[case::empty_servers(r#""machines":[@web],"servers":[]"#, "environments[0].servers")]
#[case::server_holding_a_whole_machine(r#""machines":[@web],"servers":[@web]"#, "environments[0].servers[0]")]
#[case::server_of_another_kind(r#""machines":[@web],"servers":["container:web"]"#, "environments[0].servers[0]")]
#[case::server_without_its_kind(r#""machines":[@web],"servers":["web"]"#, "environments[0].servers[0]")]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps")]
#[case::app_without_its_kind(r#""apps":["portfolio"]"#, "environments[0].apps[0]")]
#[case::app_of_another_kind(r#""apps":["container:portfolio"]"#, "environments[0].apps[0]")]
#[case::lifetime_of_an_environment(r#""lifetime":"stable""#, "environments[0].lifetime")]
fn refused_environment_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_eq!(fault(&production(fields)).map(|_| ()), Err(path.to_owned()), "decisions [147], [156], [167], and [373]: production {fields}");
}

#[rstest]
#[case::without_capacity(r#"{"id":"machine:web"}"#, "")]
#[case::as_a_list(r#"["machine:web",{"ssh":{"host":"203.0.113.7"}}]"#, "")]
#[case::without_identity(r#"{"capacity":{"ssh":{"host":"203.0.113.7"}}}"#, "")]
#[case::identity_of_another_kind(r#"{"id":"environment:web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#, ".id")]
#[case::identity_with_a_refused_name(r#"{"id":"machine:Web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#, ".id")]
#[case::form_in_place_of_capacity(r#"{"id":"machine:web","form":{"ssh":{"host":"203.0.113.7"}}}"#, ".form")]
#[case::service_on_a_machine(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}},"services":["postgres"]}"#, ".services")]
#[case::capacity_outside_its_forms(r#"{"id":"machine:web","capacity":{"vps":{"host":"203.0.113.7"}}}"#, ".capacity")]
#[case::capacity_of_no_form(r#"{"id":"machine:web","capacity":{}}"#, ".capacity")]
#[case::capacity_of_two_forms(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"},"hetzner.server":{"size":"<plan>"}}}"#, ".capacity")]
#[case::ssh_as_a_bare_word(r#"{"id":"machine:web","capacity":"ssh"}"#, ".capacity")]
#[case::ssh_without_host(r#"{"id":"machine:web","capacity":{"ssh":{"user":"deploy"}}}"#, ".capacity.ssh")]
#[case::ssh_as_a_list(r#"{"id":"machine:web","capacity":{"ssh":["203.0.113.7",null]}}"#, ".capacity.ssh")]
#[case::ssh_with_a_port(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","port":22}}}"#, ".capacity.ssh.port")]
#[case::ssh_with_a_key(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","key":"~/.ssh/id_ed25519"}}}"#, ".capacity.ssh.key")]
#[case::host_with_a_port(r#"{"id":"machine:web","capacity":{"ssh":{"host":"box.example.com:22"}}}"#, ".capacity.ssh.host")]
#[case::host_as_a_number(r#"{"id":"machine:web","capacity":{"ssh":{"host":3405803783}}}"#, ".capacity.ssh.host")]
#[case::user_as_a_number(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","user":0}}}"#, ".capacity.ssh.user")]
fn refused_machine_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""machines":[{row}]"#))).map(|_| ()), Err(format!("environments[0].machines[0]{path}")), "decisions [148] and [186]: machine {row}");
}

#[rstest]
#[case::without_part(r#"{"id":"instance:main"}"#, "")]
#[case::without_identity(r#"{"part":"postgres"}"#, "")]
#[case::as_a_list(r#"["postgres","instance:main",null,null,null,{}]"#, "")]
#[case::part_of_a_member(r#"{"part":"valkey","id":"instance:main"}"#, ".part")]
#[case::part_of_a_queue(r#"{"part":"queue","id":"instance:main"}"#, ".part")]
#[case::part_of_a_called_request(r#"{"part":{"postgres":{}},"id":"instance:main"}"#, ".part")]
#[case::part_capitalized(r#"{"part":"Postgres","id":"instance:main"}"#, ".part")]
#[case::identity_of_another_kind(r#"{"part":"postgres","id":"container:main"}"#, ".id")]
#[case::identity_without_its_kind(r#"{"part":"postgres","id":"main"}"#, ".id")]
#[case::lifetime_of_an_instance(r#"{"part":"postgres","id":"instance:main","lifetime":"ephemeral"}"#, ".lifetime")]
#[case::major_zero(r#"{"part":"postgres","id":"instance:main","major":0}"#, ".major")]
#[case::major_past_the_highest(r#"{"part":"postgres","id":"instance:main","major":65536}"#, ".major")]
#[case::major_negative(r#"{"part":"postgres","id":"instance:main","major":-19}"#, ".major")]
#[case::major_of_a_fraction(r#"{"part":"postgres","id":"instance:main","major":19.1}"#, ".major")]
#[case::major_as_text(r#"{"part":"postgres","id":"instance:main","major":"19"}"#, ".major")]
#[case::on_holding_a_whole_machine(r#"{"part":"postgres","id":"instance:main","on":@web}"#, ".on")]
#[case::serves_empty(r#"{"part":"postgres","id":"instance:main","serves":[]}"#, ".serves")]
#[case::serves_an_app_without_its_kind(r#"{"part":"postgres","id":"instance:main","serves":["portfolio"]}"#, ".serves[0]")]
#[case::serves_a_container(r#"{"part":"postgres","id":"instance:main","serves":["container:search"]}"#, ".serves[0]")]
#[case::serves_an_unnamed_request(r#"{"part":"postgres","id":"instance:main","serves":["queue"]}"#, ".serves[0]")]
#[case::serves_a_number(r#"{"part":"postgres","id":"instance:main","serves":[42]}"#, ".serves[0]")]
#[case::serves_an_object_of_no_key(r#"{"part":"postgres","id":"instance:main","serves":[{}]}"#, ".serves[0]")]
#[case::serves_a_queue_its_app_alone_holds(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"retention":"1d"}}]}"#, ".serves[0]")]
#[case::serves_a_queue_holding_no_name(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{}}]}"#, ".serves[0].queue")]
#[case::serves_a_queue_as_a_list(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":["uploads"]}]}"#, ".serves[0].queue")]
#[case::serves_a_queue_with_a_refused_name(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"Uploads"}}]}"#, ".serves[0].queue.name")]
#[case::serves_a_queue_with_a_field_it_does_not_hold(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads","port":5432}}]}"#, ".serves[0].queue.port")]
#[case::serves_a_request_other_than_a_queue(r#"{"part":"postgres","id":"instance:main","serves":[{"postgres":{}}]}"#, ".serves[0]")]
#[case::serves_a_queue_and_a_second_key(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads"},"postgres":{}}]}"#, ".serves[0]")]
#[case::keep_outside_its_words(r#"{"part":"postgres","id":"instance:main","keep":{"restart":"sometimes"}}"#, ".keep.restart")]
#[case::keep_as_a_list(r#"{"part":"postgres","id":"instance:main","keep":[]}"#, ".keep")]
#[case::field_an_instance_does_not_hold(r#"{"part":"postgres","id":"instance:main","port":5432}"#, ".port")]
fn refused_instance_is_named_by_its_path(#[case] instance: &str, #[case] path: &str) {
    assert_eq!(
        fault(&production(&format!(r#""machines":[@web],"instances":[{instance}]"#))).map(|_| ()),
        Err(format!("environments[0].instances[0]{path}")),
        "decisions [143], [153], [171], [174], [371], and [373]: instance {instance}"
    );
}

#[rstest]
#[case::as_a_list(r#"[{"app":"app:portfolio","process":"work"},"machine:web"]"#, "")]
#[case::process_as_text(r#"{"process":"portfolio.work","machine":"machine:web"}"#, ".process")]
#[case::process_as_a_list(r#"{"process":["app:portfolio","work"],"machine":"machine:web"}"#, ".process")]
#[case::process_by_name_in_place_of_process(r#"{"process":{"app":"app:portfolio","name":"work"},"machine":"machine:web"}"#, ".process.name")]
#[case::process_without_its_app(r#"{"process":{"process":"work"},"machine":"machine:web"}"#, ".process")]
#[case::process_without_its_name(r#"{"process":{"app":"app:portfolio"},"machine":"machine:web"}"#, ".process")]
#[case::process_of_an_app_of_another_kind(r#"{"process":{"app":"container:portfolio","process":"work"},"machine":"machine:web"}"#, ".process.app")]
#[case::process_with_a_refused_name(r#"{"process":{"app":"app:portfolio","process":"Work"},"machine":"machine:web"}"#, ".process.process")]
#[case::process_with_a_field_it_does_not_hold(r#"{"process":{"app":"app:portfolio","process":"work","port":3000},"machine":"machine:web"}"#, ".process.port")]
#[case::machine_held_whole(r#"{"process":{"app":"app:portfolio","process":"work"},"machine":@web}"#, ".machine")]
#[case::machine_of_another_kind(r#"{"process":{"app":"app:portfolio","process":"work"},"machine":"container:web"}"#, ".machine")]
#[case::without_machine(r#"{"process":{"app":"app:portfolio","process":"work"}}"#, "")]
#[case::without_process(r#"{"machine":"machine:web"}"#, "")]
#[case::row_with_an_identity(r#"{"id":"place:work","process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}"#, ".id")]
fn refused_place_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""machines":[@web],"place":[{row}]"#))).map(|_| ()), Err(format!("environments[0].place[0]{path}")), "decisions [146] and [150]: place {row}");
}

#[rstest]
#[case::without_zone(r#"{"target":{"app":"app:portfolio","process":"web"}}"#, "")]
#[case::without_target(r#"{"zone":"zone:example.com"}"#, "")]
#[case::as_a_list(r#"["zone:example.com",{"app":"app:portfolio","process":"web"},null,null]"#, "")]
#[case::zone_without_its_kind(r#"{"zone":"example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::zone_with_a_refused_domain(r#"{"zone":"zone:Example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::zone_held_whole(r#"{"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::target_an_app(r#"{"zone":"zone:example.com","target":"app:portfolio"}"#, ".target")]
#[case::target_a_number(r#"{"zone":"zone:example.com","target":3000}"#, ".target")]
#[case::target_process_without_its_name(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio"}}"#, ".target")]
#[case::target_process_without_its_app(r#"{"zone":"zone:example.com","target":{"process":"web"}}"#, ".target")]
#[case::target_process_with_a_refused_name(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"Web"}}"#, ".target.process")]
#[case::target_process_of_an_app_of_another_kind(r#"{"zone":"zone:example.com","target":{"app":"daemon:portfolio","process":"web"}}"#, ".target.app")]
#[case::target_process_with_a_field_it_does_not_hold(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web","port":3000}}"#, ".target.port")]
#[case::host_capitalized(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"WWW"}"#, ".host")]
#[case::path_without_slash(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"shop"}"#, ".path")]
#[case::path_empty(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":""}"#, ".path")]
#[case::path_with_whitespace(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/my shop"}"#, ".path")]
#[case::health_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"health":"/health"}"#, ".health")]
#[case::access_policy(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"access":"private"}"#, ".access")]
#[case::row_with_an_identity(r#"{"id":"route:web","zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".id")]
fn refused_route_is_named_by_its_path(#[case] route: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""routes":[{route}]"#))).map(|_| ()), Err(format!("environments[0].routes[0]{path}")), "decisions [151], [176], and [374]: route {route}");
}

#[rstest]
#[case::without_values(r#"{"app":"app:portfolio"}"#, "")]
#[case::without_app(r#"{"values":{"logLevel":"warn"}}"#, "")]
#[case::as_a_list(r#"["app:portfolio",{"logLevel":"warn"}]"#, "")]
#[case::app_of_another_kind(r#"{"app":"machine:portfolio","values":{"logLevel":"warn"}}"#, ".app")]
#[case::values_as_a_list(r#"{"app":"app:portfolio","values":["warn"]}"#, ".values")]
#[case::value_of_a_number(r#"{"app":"app:portfolio","values":{"logLevel":3}}"#, ".values.logLevel")]
#[case::value_of_null(r#"{"app":"app:portfolio","values":{"logLevel":null}}"#, ".values.logLevel")]
#[case::value_as_a_setting(r#"{"app":"app:portfolio","values":{"logLevel":{"setting":"warn"}}}"#, ".values.logLevel")]
#[case::key_with_an_underscore(r#"{"app":"app:portfolio","values":{"log_level":"warn"}}"#, ".values.log_level")]
#[case::key_repeated(r#"{"app":"app:portfolio","values":{"logLevel":"warn","logLevel":"error"}}"#, ".values")]
#[case::row_with_an_identity(r#"{"id":"set:portfolio","app":"app:portfolio","values":{"logLevel":"warn"}}"#, ".id")]
fn refused_set_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""settings":[{row}]"#))).map(|_| ()), Err(format!("environments[0].settings[0]{path}")), "decisions [146] and [152]: set {row}");
}

#[rstest]
#[case::container_port_zero(r#""containers":[{"id":"container:search","image":"<image>","port":0}]"#, "environments[0].containers[0].port")]
#[case::container_port_above_the_highest(r#""containers":[{"id":"container:search","image":"<image>","port":65536}]"#, "environments[0].containers[0].port")]
#[case::container_port_as_text(r#""containers":[{"id":"container:search","image":"<image>","port":"8080"}]"#, "environments[0].containers[0].port")]
#[case::container_on_a_whole_machine(r#""machines":[@web],"containers":[{"id":"container:search","image":"<image>","on":@web}]"#, "environments[0].containers[0].on")]
#[case::daemon_on_another_kind(r#""daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"daemon:web"}]"#, "environments[0].daemons[0].on")]
#[case::daemon_with_a_port(r#""daemons":[{"id":"daemon:exporter","command":["exporter"],"port":9100}]"#, "environments[0].daemons[0].port")]
#[case::daemon_with_a_lifetime(r#""daemons":[{"id":"daemon:exporter","command":["exporter"],"lifetime":"stable"}]"#, "environments[0].daemons[0].lifetime")]
fn refused_container_or_daemon_of_an_environment_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_eq!(fault(&production(fields)).map(|_| ()), Err(path.to_owned()), "decisions [154] and [196]: production {fields}");
}

#[rstest]
#[case::on(r#"{"on":"machine:web"}"#, "local.on")]
#[case::scheduling(r#"{"scheduling":"machine"}"#, "local.scheduling")]
#[case::servers(r#"{"servers":["machine:web"]}"#, "local.servers")]
#[case::forms(r#"{"forms":[]}"#, "local.forms")]
#[case::members(r#"{"members":[]}"#, "local.members")]
#[case::backup(r#"{"backup":{"backblaze.b2":{"bucket":"tools-backup"}}}"#, "local.backup")]
#[case::instances(r#"{"instances":[{"part":"postgres","id":"instance:main"}]}"#, "local.instances")]
#[case::place(r#"{"place":[]}"#, "local.place")]
#[case::routes(r#"{"routes":[]}"#, "local.routes")]
#[case::settings(r#"{"settings":[]}"#, "local.settings")]
#[case::apps(r#"{"apps":["app:portfolio"]}"#, "local.apps")]
#[case::hosting(r#"{"hosting":"self"}"#, "local.hosting")]
fn field_local_does_not_keep_is_refused_at_its_path(#[case] local: &str, #[case] path: &str) {
    assert_eq!(refused_at(Some(ACCOUNT), Some(local), BARE).map(|_| ()), Err(path.to_owned()), "decision [175]: local {local}");
}

// --- [RULES]

#[rstest]
#[case::environment_twice(r#"[{"id":"environment:production"},{"id":"environment:production"}]"#, Kind::Environment, "production")]
#[case::environment_three_times(r#"[{"id":"environment:production"},{"id":"environment:production"},{"id":"environment:production"}]"#, Kind::Environment, "production")]
#[case::machine_twice_in_one_list(r#"[{"id":"environment:production","machines":[@web,@web]}]"#, Kind::Machine, "web")]
#[case::machine_of_one_name_and_two_capacities_in_two_environments(
    r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.99"}}}]}]"#,
    Kind::Machine,
    "web"
)]
#[case::container_twice_in_one_environment(
    r#"[{"id":"environment:production","containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<other>"}]}]"#,
    Kind::Container,
    "search",
    "production"
)]
#[case::container_twice_in_the_second_environment(
    r#"[{"id":"environment:production"},{"id":"environment:staging","containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<other>"}]}]"#,
    Kind::Container,
    "search",
    "staging"
)]
#[case::daemon_twice_in_one_environment(
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:exporter","command":["a"]},{"id":"daemon:exporter","command":["b"]}]}]"#,
    Kind::Daemon,
    "exporter",
    "production"
)]
#[case::instance_twice_in_one_environment_of_two_parts(
    r#"[{"id":"environment:production","instances":[{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:main"}]}]"#,
    Kind::Instance,
    "main",
    "production"
)]
fn one_identity_declared_twice_in_its_scope_is_refused_once_by_that_scope(
    #[case] environments: &str,
    #[case] kind: Kind,
    #[case] name: &str,
    #[case(opt)] scope: Option<&str>,
) -> Result<(), Box<dyn core::error::Error>> {
    let by = scope.map_or(Ok(Subject::Backend), |scope| thing(Kind::Environment, scope))?;
    let want = Refusal::Duplicate { subject: thing(kind, name)?, by: BTreeSet::from([by]) };
    assert_eq!(broken(environments)?, Some(nev![want]), "decisions [141], [143], [144], and [158]: unique in its environment, or in the backend where none is named: {environments}");
    Ok(())
}

#[rstest]
#[case::container_in_two_environments(
    r#"[{"id":"environment:production","containers":[{"id":"container:search","image":"<image>"}]},{"id":"environment:staging","containers":[{"id":"container:search","image":"<image>"}]}]"#
)]
#[case::daemon_in_two_environments(
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:exporter","command":["exporter"]}]},{"id":"environment:staging","daemons":[{"id":"daemon:exporter","command":["exporter"]}]}]"#
)]
#[case::instance_in_two_environments(
    r#"[{"id":"environment:production","instances":[{"part":"postgres","id":"instance:main"}]},{"id":"environment:staging","instances":[{"part":"postgres","id":"instance:main"}]}]"#
)]
#[case::container_daemon_and_instance_of_one_name_in_one_environment(
    r#"[{"id":"environment:production","containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:search","command":["search"]}],
         "instances":[{"part":"postgres","id":"instance:search"}]}]"#
)]
#[case::machine_and_environment_of_one_name(r#"[{"id":"environment:web","machines":[@web]}]"#)]
#[case::machines_of_two_names_in_two_environments(r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[@box]}]"#)]
fn one_name_in_two_scopes_or_two_kinds_is_kept(#[case] environments: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(environments)?, None, "decisions [143] and [144]: unique in its environment, and two kinds can share a name: {environments}");
    Ok(())
}

#[rstest]
#[case::container(r#"{"containers":[{"id":"container:search","image":"<image>"}]}"#, r#""containers":[{"id":"container:search","image":"<image>"}]"#)]
#[case::daemon(r#"{"daemons":[{"id":"daemon:exporter","command":["exporter"]}]}"#, r#""daemons":[{"id":"daemon:exporter","command":["exporter"]}]"#)]
fn one_name_in_local_and_in_an_environment_is_kept(#[case] local: &str, #[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken_under(Some(ACCOUNT), Some(local), &production(fields))?, None, "decision [144]: `local` counts as one environment: {local}, {fields}");
    Ok(())
}

#[rstest]
#[case::container_though_the_machine_exists(
    r#"{"containers":[{"id":"container:search","image":"<image>","on":"machine:web"}]}"#,
    r#"[{"id":"environment:production","machines":[@web]}]"#,
    Kind::Container,
    "search",
    "web"
)]
#[case::daemon_though_the_machine_exists(
    r#"{"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:web"}]}"#,
    r#"[{"id":"environment:production","machines":[@web]}]"#,
    Kind::Daemon,
    "exporter",
    "web"
)]
#[case::container_with_no_environment(r#"{"containers":[{"id":"container:search","image":"<image>","on":"machine:box"}]}"#, "[]", Kind::Container, "search", "box")]
fn thing_of_local_placed_on_a_machine_is_refused_as_naming_what_local_does_not_hold(
    #[case] local: &str,
    #[case] environments: &str,
    #[case] kind: Kind,
    #[case] name: &str,
    #[case] named: &str,
) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(thing(kind, name)?, thing(Kind::Machine, named)?, Subject::Local);
    assert_eq!(broken_under(Some(ACCOUNT), Some(local), environments)?, Some(nev![want]), "decision [154]: `on` in `local`: {local}, environments {environments}");
    Ok(())
}

#[rstest]
#[case::on_of_the_environment(r#""machines":[@web],"on":"machine:far""#, Kind::Environment, "production")]
#[case::server_after_a_listed_server(r#""machines":[@web],"servers":["machine:web","machine:far"]"#, Kind::Environment, "production")]
#[case::on_of_an_instance(r#""machines":[@web],"instances":[{"part":"postgres","id":"instance:main","on":"machine:far"}]"#, Kind::Instance, "main")]
#[case::on_of_a_container(r#""machines":[@web],"containers":[{"id":"container:search","image":"<image>","on":"machine:far"}]"#, Kind::Container, "search")]
#[case::on_of_a_daemon(r#""machines":[@web],"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:far"}]"#, Kind::Daemon, "exporter")]
#[case::on_of_an_environment_of_no_machine(r#""on":"machine:far""#, Kind::Environment, "production")]
fn field_naming_a_machine_outside_its_environment_is_refused_by_what_names_it(#[case] fields: &str, #[case] kind: Kind, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(thing(kind, name)?, thing(Kind::Machine, "far")?, in_production()?);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [147] and [158]: production {fields}");
    Ok(())
}

#[rstest]
#[case::on_and_servers(r#""machines":[@web],"on":"machine:far","servers":["machine:far"]"#, thing(Kind::Machine, "far"), in_production())]
#[case::server_twice(r#""machines":[@web],"servers":["machine:far","machine:far"]"#, thing(Kind::Machine, "far"), in_production())]
#[case::app_twice_in_apps(r#""apps":["app:shop","app:shop"]"#, thing(Kind::App, "shop"), Ok(Subject::Backend))]
fn one_thing_named_twice_outside_its_scope_is_refused_once(
    #[case] fields: &str,
    #[case] names: Result<Subject, Refusal>,
    #[case] within: Result<Subject, Refusal>,
) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(in_production()?, names?, within?);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [158] and [160]: one relation, refused once: production {fields}");
    Ok(())
}

#[test]
fn machine_and_instance_named_local_are_kept() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[{"id":"machine:local","capacity":{"ssh":{"host":"10.0.0.1"}}}],"on":"machine:local","instances":[{"part":"postgres","id":"instance:local"}]"#;
    assert_eq!(broken(&production(fields))?, None, "decision [145]: the name `local` is refused for an environment alone: production {fields}");
    Ok(())
}

#[test]
fn place_row_naming_a_machine_outside_its_environment_is_refused_by_its_fields() -> Result<(), Box<dyn core::error::Error>> {
    let fields =
        r#""machines":[@web],"place":[{"process":{"app":"app:portfolio","process":"web"},"machine":"machine:web"},{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:far"}]"#;
    let want = unresolved(Subject::from(Row::Place { process: portfolio("work")?, machine: machine("far")? }), thing(Kind::Machine, "far")?, in_production()?);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [146] and [158]: a row by the fields that make it, past a row on its machine: production {fields}");
    Ok(())
}

#[rstest]
#[case::on_of_the_environment(r#""machines":[@web,@far],"on":"machine:far""#)]
#[case::server(r#""machines":[@web,@far],"servers":["machine:far"]"#)]
#[case::place_row(r#""machines":[@web,@far],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:far"}]"#)]
#[case::on_of_an_instance(r#""machines":[@web,@far],"instances":[{"part":"postgres","id":"instance:main","on":"machine:far"}]"#)]
#[case::on_of_a_container(r#""machines":[@web,@far],"containers":[{"id":"container:search","image":"<image>","on":"machine:far"}]"#)]
#[case::on_of_a_daemon(r#""machines":[@web,@far],"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:far"}]"#)]
fn field_naming_a_machine_of_its_environment_is_kept(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decision [158]: production {fields}");
    Ok(())
}

#[test]
fn machine_of_another_environment_is_outside_this_one() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[{"id":"environment:production","machines":[@web],"on":"machine:far"},{"id":"environment:staging","machines":[@far]}]"#;
    let want = unresolved(in_production()?, thing(Kind::Machine, "far")?, in_production()?);
    assert_eq!(broken(environments)?, Some(nev![want]), "decision [147]: an environment's own `machines` is a machine's one home: {environments}");
    Ok(())
}

#[test]
fn servers_under_a_stated_machine_scheduling_are_refused_by_their_environment() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@one],"scheduling":"machine","servers":["machine:one"]"#;
    let want = Refusal::Unhonored { subject: in_production()?, field: Field::Servers, by: By::Unclustered };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [158]: production {fields}");
    Ok(())
}

#[rstest]
#[case::servers_with_scheduling_unstated(r#""machines":[@one],"servers":["machine:one"]"#)]
#[case::several_machines_and_no_on_under_a_stated_machine_scheduling(r#""machines":[@one,@two],"scheduling":"machine""#)]
fn rule_of_a_scheduling_reads_only_what_its_writer_stated(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decisions [157] and [163]: a rule that reads a default is the resolver's: production {fields}");
    Ok(())
}

#[rstest]
#[case::in_apps(r#""apps":["app:portfolio","app:shop"]"#, Kind::Environment, "production")]
#[case::in_serves(r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio","app:shop"]}]"#, Kind::Instance, "jobs")]
fn app_the_backend_does_not_declare_is_refused_by_what_names_it(#[case] fields: &str, #[case] kind: Kind, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(thing(kind, name)?, thing(Kind::App, "shop")?, Subject::Backend);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [160]: listed after an app the backend declares: production {fields}");
    Ok(())
}

#[test]
fn set_row_of_an_app_the_backend_does_not_declare_is_refused_by_that_row() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#;
    let want = unresolved(Subject::from(Row::Set { app: app("shop")? }), thing(Kind::App, "shop")?, Subject::Backend);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [160]: the app alone, since no key of an undeclared app is known: production {fields}");
    Ok(())
}

#[test]
fn named_queue_no_app_requests_is_refused_by_its_instance() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""instances":[{"part":"postgres","id":"instance:jobs","serves":[{"queue":{"name":"thumbs"}}]}]"#;
    let want = unresolved(thing(Kind::Instance, "jobs")?, Subject::Owner(Owner::Backend { name: Name::try_new("thumbs")? }), Subject::Backend);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [160]: production {fields}");
    Ok(())
}

#[test]
fn rows_of_an_app_apps_leaves_out_are_refused_each_by_its_row() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""apps":["app:docs"],"instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio"]}],"settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]"#;
    let want = [
        unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "portfolio")?, in_production()?),
        unresolved(Subject::from(Row::Set { app: app("portfolio")? }), thing(Kind::App, "portfolio")?, in_production()?),
    ];
    assert_refusals(broken(&production(fields))?, &want, &format!("decision [160]: a `serves` entry and a set row, in any order: production {fields}"));
    Ok(())
}

#[test]
fn place_row_of_an_app_apps_leaves_out_is_refused_by_its_fields() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@web],"apps":["app:docs"],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}]"#;
    let want = unresolved(Subject::from(Row::Place { process: portfolio("work")?, machine: machine("web")? }), thing(Kind::App, "portfolio")?, in_production()?);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [146] and [160]: production {fields}");
    Ok(())
}

#[test]
fn place_row_of_an_app_the_backend_does_not_declare_is_refused_by_its_fields() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@web],"place":[{"process":{"app":"app:shop","process":"work"},"machine":"machine:web"}]"#;
    let want = unresolved(Subject::from(Row::Place { process: process("shop", "work")?, machine: machine("web")? }), thing(Kind::App, "shop")?, Subject::Backend);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [146] and [160]: production {fields}");
    Ok(())
}

#[rstest]
#[case::process_its_app_does_not_declare("portfolio", "cron")]
#[case::implied_web_of_an_app_of_no_processes("docs", "web")]
fn place_row_of_a_process_its_app_does_not_declare_is_refused_by_its_fields(#[case] app_name: &str, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let first = r#"{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}"#;
    let fields = format!(r#""machines":[@web],"place":[{first},{{"process":{{"app":"app:{app_name}","process":"{name}"}},"machine":"machine:web"}}]"#);
    let want = unresolved(Subject::from(Row::Place { process: process(app_name, name)?, machine: machine("web")? }), Subject::Process(process(app_name, name)?), thing(Kind::App, app_name)?);
    assert_eq!(broken(&production(&fields))?, Some(nev![want]), "decisions [146], [160], and [372]: past a row of a declared process: production {fields}");
    Ok(())
}

#[rstest]
#[case::every_app(r#""machines":[@web],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}]"#)]
#[case::apps_holding_its_app(r#""machines":[@web],"apps":["app:portfolio"],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}]"#)]
fn place_row_of_a_declared_process_the_environment_runs_is_kept(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decision [160]: production {fields}");
    Ok(())
}

#[rstest]
#[case::zone_the_account_lacks(r#"{"zone":"zone:example.net","target":{"app":"app:portfolio","process":"web"},"host":"api","path":"/v1"}"#, ACCOUNT, "example.net", "api", "/v1")]
#[case::account_of_no_zone(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#, "{}", "example.com")]
fn route_to_a_zone_the_account_lacks_is_refused_by_its_address(
    #[case] route: &str,
    #[case] account: &str,
    #[case] domain: &str,
    #[case(opt)] host: Option<&str>,
    #[case(opt)] path: Option<&str>,
) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(address(domain, host, path)?, Subject::Zone(zone(domain)?), Subject::Account);
    assert_eq!(broken_under(Some(account), None, &production(&format!(r#""routes":[{route}]"#)))?, Some(nev![want]), "decisions [146] and [161]: account {account}, route {route}");
    Ok(())
}

#[test]
fn route_of_a_backend_with_no_account_is_refused_by_its_address() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}]"#;
    let want = unresolved(address("example.com", None, None)?, Subject::Zone(zone("example.com")?), Subject::Account);
    assert_eq!(broken_under(None, None, &production(fields))?, Some(nev![want]), "decision [161]: no account holds no zone: production {fields}");
    Ok(())
}

#[rstest]
#[case::process_its_app_does_not_declare("portfolio", "cron")]
#[case::implied_web_of_an_app_of_no_processes("docs", "web")]
fn route_to_a_process_its_app_does_not_declare_is_refused_by_its_address(#[case] app_name: &str, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""routes":[{{"zone":"zone:example.com","target":{{"app":"app:{app_name}","process":"{name}"}}}}]"#);
    let want = unresolved(address("example.com", None, None)?, Subject::Process(process(app_name, name)?), thing(Kind::App, app_name)?);
    assert_eq!(broken(&production(&fields))?, Some(nev![want]), "decisions [161] and [372]: production {fields}");
    Ok(())
}

#[test]
fn route_to_a_process_of_an_app_apps_leaves_out_is_refused_by_its_address() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""apps":["app:docs"],"routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}]"#;
    let want = unresolved(address("example.com", None, None)?, thing(Kind::App, "portfolio")?, in_production()?);
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [161]: production {fields}");
    Ok(())
}

#[rstest]
#[case::declared_nowhere(None, r#"[{"id":"environment:production","routes":[{"zone":"zone:example.com","target":"container:search"}]}]"#)]
#[case::in_another_environment(
    None,
    r#"[{"id":"environment:production","routes":[{"zone":"zone:example.com","target":"container:search"}]},
        {"id":"environment:staging","containers":[{"id":"container:search","image":"<image>","port":7700}]}]"#
)]
#[case::under_another_name(
    None,
    r#"[{"id":"environment:production","containers":[{"id":"container:index","image":"<image>","port":7700}],"routes":[{"zone":"zone:example.com","target":"container:search"}]}]"#
)]
#[case::in_local_alone(
    Some(r#"{"containers":[{"id":"container:search","image":"<image>","port":7700}]}"#),
    r#"[{"id":"environment:production","routes":[{"zone":"zone:example.com","target":"container:search"}]}]"#
)]
fn route_to_a_container_its_environment_lacks_is_refused_by_its_address(#[case] local: Option<&str>, #[case] environments: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(address("example.com", None, None)?, thing(Kind::Container, "search")?, in_production()?);
    assert_eq!(broken_under(Some(ACCOUNT), local, environments)?, Some(nev![want]), "decisions [144], [161], and [177]: a route's container sits in its environment: local {local:?}, {environments}");
    Ok(())
}

#[rstest]
#[case::process_with_no_port(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"work"}}"#)]
#[case::container_with_no_port(r#"{"zone":"zone:example.com","target":"container:search","host":"search","path":"/search"}"#, "search", "/search")]
fn route_to_a_target_of_no_port_is_refused_by_its_address(#[case] route: &str, #[case(opt)] host: Option<&str>, #[case(opt)] path: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>"}}],"routes":[{route}]"#);
    let want = Refusal::Unhonored { subject: address("example.com", host, path)?, field: Field::Target, by: By::Port };
    assert_eq!(broken(&production(&fields))?, Some(nev![want]), "decisions [161] and [196]: production {fields}");
    Ok(())
}

#[rstest]
#[case::process_with_a_port(r#""routes":[{"zone":"zone:example.org","target":{"app":"app:portfolio","process":"web"}}]"#)]
#[case::container_with_a_port_listed_second(
    r#""containers":[{"id":"container:index","image":"<image>"},{"id":"container:search","image":"<image>","port":7700}],"routes":[{"zone":"zone:example.com","target":"container:search"}]"#
)]
fn route_to_a_port_of_its_environment_under_a_zone_of_the_account_is_kept(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decisions [161] and [196]: production {fields}");
    Ok(())
}

#[rstest]
#[case::apex_twice(r#"[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}},{"zone":"zone:example.com","target":"container:search"}]"#)]
#[case::apex_three_times(
    r#"[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}},{"zone":"zone:example.com","target":"container:search"},{"zone":"zone:example.com","target":"container:search"}]"#
)]
#[case::path_alone_twice(
    r#"[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/shop"},{"zone":"zone:example.com","target":"container:search","path":"/shop"}]"#,
    _,
    "/shop"
)]
#[case::host_and_path_twice(
    r#"[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www","path":"/shop"},{"zone":"zone:example.com","target":"container:search","host":"www","path":"/shop"}]"#,
    "www",
    "/shop"
)]
fn routes_of_one_zone_host_and_path_are_refused_once_by_their_environment(
    #[case] routes: &str,
    #[case(opt)] host: Option<&str>,
    #[case(opt)] path: Option<&str>,
) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>","port":7700}}],"routes":{routes}"#);
    let want = Refusal::Duplicate { subject: address("example.com", host, path)?, by: BTreeSet::from([in_production()?]) };
    assert_eq!(broken(&production(&fields))?, Some(nev![want]), "decision [161]: production {fields}");
    Ok(())
}

#[rstest]
#[case::same_host_and_two_paths(r#""host":"www","path":"/shop""#, r#""host":"www","path":"/blog""#, "example.com")]
#[case::same_path_and_two_hosts(r#""host":"www","path":"/shop""#, r#""host":"shop","path":"/shop""#, "example.com")]
#[case::same_host_and_path_under_two_zones(r#""host":"www","path":"/shop""#, r#""host":"www","path":"/shop""#, "example.org")]
#[case::apex_and_a_host(r#""path":"/shop""#, r#""host":"www","path":"/shop""#, "example.com")]
#[case::a_path_and_none(r#""host":"www""#, r#""host":"www","path":"/shop""#, "example.com")]
fn two_routes_apart_in_one_of_zone_host_and_path_are_kept(#[case] first: &str, #[case] second: &str, #[case] domain: &str) -> Result<(), Box<dyn core::error::Error>> {
    let (to_web, to_search) =
        (format!(r#"{{"zone":"zone:example.com","target":{{"app":"app:portfolio","process":"web"}},{first}}}"#), format!(r#"{{"zone":"zone:{domain}","target":"container:search",{second}}}"#));
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>","port":7700}}],"routes":[{to_web},{to_search}]"#);
    assert_eq!(broken(&production(&fields))?, None, "decision [161]: production {fields}");
    Ok(())
}

#[rstest]
#[case::host_of_two_environments(
    r#"[{"id":"environment:production","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www","path":"/shop"}]},
        {"id":"environment:staging","containers":[{"id":"container:search","image":"<image>","port":7700}],"routes":[{"zone":"zone:example.com","target":"container:search","host":"www"}]}]"#,
    Some("www"),
    &["production", "staging"]
)]
#[case::apex_of_three_environments_past_a_route_of_another_host(
    r#"[{"id":"environment:production","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"shop"},
                                                 {"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/docs"}]},
        {"id":"environment:staging","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/stage"}]},
        {"id":"environment:preview","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}]}]"#,
    None,
    &["production", "staging", "preview"]
)]
fn one_zone_and_host_routed_from_several_environments_is_refused_once_by_each(#[case] environments: &str, #[case] host: Option<&str>, #[case] by: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let by = by.iter().map(|name| thing(Kind::Environment, name)).collect::<Result<BTreeSet<_>, _>>()?;
    let want = Refusal::Duplicate { subject: address("example.com", host, None)?, by };
    assert_eq!(broken(environments)?, Some(nev![want]), "decision [161]: one DNS record whatever the paths, the address its zone and host: {environments}");
    Ok(())
}

#[test]
fn one_host_under_two_zones_routed_from_two_environments_is_kept() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www"}]},
        {"id":"environment:staging","routes":[{"zone":"zone:example.org","target":{"app":"app:portfolio","process":"web"},"host":"www"}]}
    ]"#;
    assert_eq!(broken(environments)?, None, "decision [161]: a DNS record is its zone and its host: {environments}");
    Ok(())
}

#[rstest]
#[case::key_its_app_does_not_state(r#"{"app":"app:portfolio","values":{"theme":"dark"}}"#, "portfolio", "theme")]
#[case::key_of_its_needs(r#"{"app":"app:portfolio","values":{"uploads":"inbox"}}"#, "portfolio", "uploads")]
#[case::key_of_an_app_of_no_settings(r#"{"app":"app:docs","values":{"logLevel":"warn"}}"#, "docs", "logLevel")]
fn set_row_naming_a_key_its_app_does_not_set_is_refused_by_that_row(#[case] row: &str, #[case] name: &str, #[case] key: &str) -> Result<(), Box<dyn core::error::Error>> {
    let owner = Subject::Owner(Owner::App { app: app(name)?, key: Key::try_new(key)? });
    let want = unresolved(Subject::from(Row::Set { app: app(name)? }), owner, thing(Kind::App, name)?);
    assert_eq!(broken(&production(&format!(r#""settings":[{row}]"#)))?, Some(nev![want]), "decision [152]: a key the app lacks: set {row}");
    Ok(())
}

#[test]
fn set_row_naming_a_secret_is_refused_by_that_row() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""settings":[{"app":"app:portfolio","values":{"stripeKey":"sk_live"}}]"#;
    let want = Refusal::Unhonored { subject: Subject::from(Row::Set { app: app("portfolio")? }), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [152]: a `secret()` key, never written in code: production {fields}");
    Ok(())
}

#[rstest]
#[case::twice_the_first_of_no_value(r#"[{"app":"app:portfolio","values":{}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#)]
#[case::three_times(r#"[{"app":"app:portfolio","values":{"logLevel":"warn"}},{"app":"app:portfolio","values":{"logLevel":"error"}},{"app":"app:portfolio","values":{}}]"#)]
fn second_set_row_of_one_app_is_refused_once_by_its_environment(#[case] settings: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = Refusal::Duplicate { subject: Subject::from(Row::Set { app: app("portfolio")? }), by: BTreeSet::from([in_production()?]) };
    assert_eq!(broken(&production(&format!(r#""settings":{settings}"#)))?, Some(nev![want]), "decisions [152] and [373]: one row per app, a row of no value counting: {settings}");
    Ok(())
}

#[rstest]
#[case::plain_setting(r#"{"logLevel":"warn"}"#, "warn")]
#[case::plain_setting_of_empty_text(r#"{"logLevel":""}"#, "")]
#[case::plain_setting_of_text_within_whitespace(r#"{"logLevel":"  WARN \t"}"#, "  WARN \t")]
#[case::no_value("{}")]
fn set_row_of_a_plain_setting_of_its_app_is_kept_with_its_text_as_written(#[case] values: &str, #[case(opt)] text: Option<&str>) -> Result<(), String> {
    let settings = stated(&format!(r#""settings":[{{"app":"app:portfolio","values":{values}}}]"#))?.settings;
    let [Set { app, values: held }] = settings.as_slice() else { return Err(format!("one set row, where {settings:?}")) };
    let read = held.iter().map(|(key, value)| (key.as_ref(), value.as_str())).collect::<Vec<_>>();
    assert_eq!((app.name.as_ref(), read), ("portfolio", text.map(|written| ("logLevel", written)).into_iter().collect()), "decisions [152] and [373]: text by its key, values {values}");
    Ok(())
}

#[test]
fn set_rows_of_one_app_in_two_environments_are_kept() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]},
        {"id":"environment:staging","settings":[{"app":"app:portfolio","values":{"logLevel":"debug"}}]}
    ]"#;
    assert_eq!(broken(environments)?, None, "decision [152]: one row per app in each environment");
    Ok(())
}

#[test]
fn environment_with_machines_and_no_account_is_refused_by_environment_and_machine() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[{"id":"environment:preview"},{"id":"environment:production","machines":[@web]}]"#;
    let want = [Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoStore }, without_secrets(thing(Kind::Machine, "web")?, Field::Capacity)];
    assert_refusals(broken_under(None, None, environments)?, &want, "decision [162]: no store, and no secret store for an owned machine's key, past an environment of none, in any order");
    Ok(())
}

#[test]
fn environment_with_machines_and_no_store_is_refused_alone_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let account = format!(r#"{{"secrets":{SECRETS}}}"#);
    let environments = r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging"}]"#;
    let want = Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoStore };
    assert_eq!(broken_under(Some(&account), None, environments)?, Some(nev![want]), "decision [162]: the environment of machines alone needs `store`: account {account}");
    Ok(())
}

#[test]
fn owned_machines_and_a_store_with_no_secret_store_are_refused_each_by_its_holder() -> Result<(), Box<dyn core::error::Error>> {
    let account = format!(r#"{{"store":{STORE}}}"#);
    let want = [without_secrets(Subject::Account, Field::Store), without_secrets(thing(Kind::Machine, "web")?, Field::Capacity), without_secrets(thing(Kind::Machine, "box")?, Field::Capacity)];
    assert_refusals(broken_under(Some(&account), None, &production(r#""machines":[@web,@box]"#))?, &want, &format!("decision [162]: the store is a vendor value too, in any order: account {account}"));
    Ok(())
}

#[rstest]
#[case::machines_with_store_and_secret_store(Some(r#"{"secrets":{"doppler.project":{"name":"tools"}},"store":{"backblaze.b2":{"bucket":"tools-state"}}}"#), r#""machines":[@web]"#)]
#[case::no_machine_and_no_account(None, r#""machines":[]"#)]
#[case::no_machine_and_an_account_of_no_store(Some(r#"{"secrets":{"doppler.project":{"name":"tools"}}}"#), r#""hosting":"vendor""#)]
fn environment_whose_account_holds_what_its_machines_need_is_kept(#[case] account: Option<&str>, #[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken_under(account, None, &production(fields))?, None, "decisions [162] and [166]: account {account:?}, production {fields}");
    Ok(())
}

#[rstest]
#[case::always("always", Restart::Always)]
#[case::on_failure("on-failure", Restart::OnFailure)]
fn ephemeral_container_of_an_environment_that_restarts_is_refused_by_its_identity(#[case] word: &str, #[case] restart: Restart) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""containers":[{{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{{"restart":"{word}"}}}}]"#);
    let want = Refusal::Unhonored { subject: thing(Kind::Container, "scratch")?, field: Field::Restart(restart), by: By::Ephemeral };
    assert_eq!(broken(&production(&fields))?, Some(nev![want]), "`SHAPE.md` section 03.4, in a named environment: {fields}");
    Ok(())
}

#[test]
fn ephemeral_container_of_an_environment_that_never_restarts_is_kept() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"never"}}]"#;
    assert_eq!(broken(&production(fields))?, None, "`SHAPE.md` section 03.4: an ephemeral container restarts `never`: production {fields}");
    Ok(())
}

#[rstest]
#[case::in_local_alone(r#"{"daemons":[{"id":"daemon:net","command":["net"]}]}"#, r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]}]"#)]
#[case::in_another_environment(
    _,
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]},{"id":"environment:staging","daemons":[{"id":"daemon:net","command":["net"]}]}]"#
)]
fn daemon_after_a_daemon_of_another_environment_is_refused_by_both(#[case(opt)] local: Option<&str>, #[case] environments: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = unresolved(thing(Kind::Daemon, "sync")?, thing(Kind::Daemon, "net")?, in_production()?);
    assert_eq!(broken_under(Some(ACCOUNT), local, environments)?, Some(nev![want]), "decision [144]: `after` names a daemon of its own environment: local {local:?}, {environments}");
    Ok(())
}

#[test]
fn daemon_after_a_daemon_of_its_own_environment_is_kept() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""daemons":[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]"#;
    assert_eq!(broken(&production(fields))?, None, "decision [144]: production {fields}");
    Ok(())
}

#[test]
fn daemons_of_an_environment_around_a_ring_of_five_are_refused_each_beside_an_undeclared_one() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""daemons":[{"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:vpn"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]},
        {"id":"daemon:c","command":["c"],"after":["daemon:d"]},{"id":"daemon:d","command":["d"],"after":["daemon:e"]},{"id":"daemon:e","command":["e"],"after":["daemon:a"]}]"#;
    let mut want = ["a", "b", "c", "d", "e"].into_iter().map(|name| Name::try_new(name).map(|name| Refusal::Cycle { daemon: Id { name } })).collect::<Result<Vec<_>, _>>()?;
    want.push(unresolved(thing(Kind::Daemon, "a")?, thing(Kind::Daemon, "vpn")?, in_production()?));
    assert_refusals(broken(&production(fields))?, &want, "`DESIGN.md` section 08.3, in a named environment, each daemon on the ring and the one it lacks, in any order");
    Ok(())
}

/// Each rule is broken past the first row or key that could break it: a second route names both a zone the account lacks and an app the backend
/// does not declare, and a second set row holds a secret and a key its app lacks beside a plain setting.
#[test]
fn every_broken_rule_of_every_environment_is_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","machines":[@web],"on":"machine:far",
         "containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<image>"}],
         "routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"work"}},
                   {"zone":"zone:example.net","host":"api","path":"/docs","target":{"app":"app:shop","process":"web"}}],
         "settings":[{"app":"app:docs","values":{}},{"app":"app:portfolio","values":{"logLevel":"warn","stripeKey":"sk_live","theme":"dark"}}]},
        {"id":"environment:staging","machines":[@box],"on":"machine:far"}
    ]"#;
    let (route, set) = (address("example.net", Some("api"), Some("/docs"))?, Subject::from(Row::Set { app: app("portfolio")? }));
    let want = [
        unresolved(in_production()?, thing(Kind::Machine, "far")?, in_production()?),
        Refusal::Duplicate { subject: thing(Kind::Container, "search")?, by: BTreeSet::from([in_production()?]) },
        Refusal::Unhonored { subject: address("example.com", None, None)?, field: Field::Target, by: By::Port },
        unresolved(route.clone(), Subject::Zone(zone("example.net")?), Subject::Account),
        unresolved(route, thing(Kind::App, "shop")?, Subject::Backend),
        Refusal::Unhonored { subject: set.clone(), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret },
        unresolved(set, Subject::Owner(Owner::App { app: app("portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?),
        unresolved(thing(Kind::Environment, "staging")?, thing(Kind::Machine, "far")?, thing(Kind::Environment, "staging")?),
    ];
    assert_refusals(broken(environments)?, &want, "each rule broken, in each environment, in any order");
    Ok(())
}

#[rstest]
#[case::place_row_outside_its_environment(
    || Ok(unresolved(Subject::from(Row::Place { process: portfolio("work")?, machine: machine("far")? }), thing(Kind::Machine, "far")?, in_production()?)),
    "the place row of process `work` of `app:portfolio` on `machine:far` names `machine:far`, which `environment:production` does not hold"
)]
#[case::route_to_a_zone_the_account_lacks(
    || Ok(unresolved(address("example.net", Some("api"), Some("/v1"))?, Subject::Zone(zone("example.net")?), Subject::Account)),
    "the route to `api.example.net/v1` names `zone:example.net`, which `account` does not hold"
)]
#[case::route_to_a_process_its_app_lacks(
    || Ok(unresolved(address("example.com", None, None)?, Subject::Process(portfolio("cron")?), thing(Kind::App, "portfolio")?)),
    "the route to `example.com` names process `cron` of `app:portfolio`, which `app:portfolio` does not hold"
)]
#[case::set_row_of_a_key_its_app_lacks(
    || Ok(unresolved(Subject::from(Row::Set { app: app("portfolio")? }), Subject::Owner(Owner::App { app: app("portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?)),
    "the set row of `app:portfolio` names `portfolio.theme`, which `app:portfolio` does not hold"
)]
#[case::servers_under_machine_scheduling(
    || Ok(Refusal::Unhonored { subject: in_production()?, field: Field::Servers, by: By::Unclustered }),
    "`environment:production` holds `servers`, where `scheduling` is `'machine'`, which runs no control plane"
)]
#[case::machines_with_no_store(
    || Ok(Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoStore }),
    "`environment:production` holds `machines`, with no `store` in the account to hold its state"
)]
#[case::owned_machine_with_no_secret_store(
    || Ok(without_secrets(thing(Kind::Machine, "web")?, Field::Capacity)),
    "`machine:web` holds a `capacity`, with no `secrets` in the account to hold its credential"
)]
#[case::route_to_a_target_of_no_port(
    || Ok(Refusal::Unhonored { subject: address("example.com", Some("search"), Some("/search"))?, field: Field::Target, by: By::Port }),
    "the route to `search.example.com/search` holds a `target`, whose process or container states no `port`"
)]
#[case::set_row_of_a_secret(
    || Ok(Refusal::Unhonored { subject: Subject::from(Row::Set { app: app("portfolio")? }), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret }),
    "the set row of `app:portfolio` holds `stripeKey` in `values`, which `settings` holds as a secret, never written in code nor baked into a build"
)]
#[case::host_routed_from_two_environments(
    || Ok(Refusal::Duplicate { subject: address("example.com", Some("www"), None)?, by: BTreeSet::from([in_production()?, thing(Kind::Environment, "staging")?]) }),
    "the route to `www.example.com` is stated more than once, by `environment:production`, `environment:staging`"
)]
#[case::instance_twice(
    || Ok(Refusal::Duplicate { subject: thing(Kind::Instance, "main")?, by: BTreeSet::from([in_production()?]) }),
    "`instance:main` is stated more than once, by `environment:production`"
)]
#[case::environment_named_local(
    || Ok(Refusal::Value { rule: Rule::Identity(Kind::Environment), found: "environment:local".to_owned() }),
    "`environment:local` is not an identity written `environment:` and a name other than `local`"
)]
#[case::domain(
    || Ok(Refusal::Value { rule: Rule::Domain, found: "Example.com".to_owned() }),
    "`Example.com` is not a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all"
)]
#[case::host(|| Ok(Refusal::Value { rule: Rule::Host, found: "box:22".to_owned() }), "`box:22` is not a host: an IP address, or labels as a domain holds them")]
#[case::path(|| Ok(Refusal::Value { rule: Rule::Path, found: "shop".to_owned() }), "`shop` is not a path: `/`, then no whitespace and no control character")]
fn each_refusal_of_an_environment_prints_its_subjects_in_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "decision [387]: each relation names its subjects, and a row the fields that make it");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Every one to four labels under the domain label rule, joined by `.`, are a domain and a host kept as written; a label is held to 61 characters so that four fit in 253.
    #[test]
    fn every_domain_under_the_rule_is_a_domain_and_a_host_kept_as_written(labels in list("[a-z0-9]([a-z0-9-]{0,59}[a-z0-9])?", 1..=4)) {
        let domain = labels.join(".");
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(domain.clone()));
        prop_assert_eq!(Host::try_new(domain.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(domain));
    }

    /// Every label holding a character that is no lowercase letter, digit, or hyphen, first or last, makes its domain and its host refused as written.
    #[test]
    fn every_label_holding_a_mark_outside_the_rule_is_refused_as_a_domain_and_a_host(head in "[a-z0-9]{0,8}", mark in r"[ -,/:-@A-Z\[-`{-~üé]", tail in "[a-z0-9]{0,8}", first in any::<bool>()) {
        let label = format!("{head}{mark}{tail}");
        let domain = if first { format!("{label}.example") } else { format!("example.{label}") };
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain.clone() }));
        prop_assert_eq!(Host::try_new(domain.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Host, found: domain }));
    }

    /// Every IPv4 or IPv6 address, as Rust writes it, is a host of an owned machine, kept as written.
    #[test]
    fn every_ip_address_is_a_host_kept_as_written(address in any::<IpAddr>()) {
        let host = address.to_string();
        prop_assert_eq!(Host::try_new(host.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(host));
    }
}
