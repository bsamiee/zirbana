//! Shapes of an environment: its machines, its rows, and the containers, daemons, and instances it holds decode into the model unchanged, and what a document alone breaks is refused by its subject.

use core::num::NonZero;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use proptest::arbitrary::any;
use proptest::sample::select;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{Binary, Capacity, Container, Daemon, Document, DocumentError, Environment, Instance, Machine, Part, Place, Queue, Route, Serve, Set, Ssh, decoded};
use zirbana_types::{
    Domain, Duration, Host, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Lifetime, Name, ProcessReference, Ready, Refusal, Restart, Rule, Stop, Target, Unplaceable, Unrouted, Unsettable, Zone,
};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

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

/// A `keep` that states nothing, for rows to state one field over.
const KEEP: Keep = Keep { start: None, restart: None, attempts: None, ready: None, stop: None };

/// A document of `APPS` with this account, this `local`, and these environments, each `@<name>` written as its machine.
fn document(account: Option<&str>, local: Option<&str>, environments: &str) -> String {
    let environments = MACHINES.iter().fold(environments.to_owned(), |text, (token, machine)| text.replace(token, machine));
    let account = account.map_or_default(|account| format!(r#""account":{account},"#));
    let local = local.map_or_default(|local| format!(r#""local":{local},"#));
    format!(r#"{{"schema":"{ENGINE}","backend":"tools",{account}{local}"apps":{APPS},"environments":{environments}}}"#)
}

/// One environment `production` holding these fields.
fn production(fields: &str) -> String { format!(r#"[{{"id":"environment:production",{fields}}}]"#) }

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

/// The one environment of a golden document, with `<version>` written as the engine's.
fn golden(document: &str) -> Result<Environment, Box<dyn core::error::Error>> {
    <[Environment; 1]>::try_from(decoded(document.replace("<version>", ENGINE).as_bytes())?.environments)
        .map(|[environment]| environment)
        .map_err(|environments| format!("one environment, where the document holds {}", environments.len()).into())
}

/// Identity of the environment `production`.
fn named_production() -> Result<Id<{ Kind::Environment }>, Refusal> { Name::try_new("production").map(|name| Id { name }) }

/// Identity of a machine by its name.
fn machine(name: &str) -> Result<Id<{ Kind::Machine }>, Refusal> { Name::try_new(name).map(|name| Id { name }) }

/// Identity of an app by its name.
fn app(name: &str) -> Result<Id<{ Kind::App }>, Refusal> { Name::try_new(name).map(|name| Id { name }) }

/// A process of `portfolio` by its name.
fn portfolio(process: &str) -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: app("portfolio")?, process: Name::try_new(process)? }) }

/// A zone by its domain.
fn zone(domain: &str) -> Result<Zone, Refusal> { Domain::try_new(domain).map(|domain| Zone { domain }) }

// --- [GOLDEN]

#[test]
fn environment_of_identity_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-bare/document.json"))?;
    assert_eq!(environment.id, named_production()?, "decision [141]: `environment:` and its name");
    assert_eq!(
        (environment.machines, environment.on, environment.hosting, environment.scheduling, environment.servers, environment.instances),
        (Vec::new(), None, None, None, Vec::new(), Vec::new()),
        "decisions [99] and [166]: no machine, and no default written"
    );
    assert_eq!(
        (environment.apps, environment.place, environment.routes, environment.settings, environment.containers, environment.daemons),
        (None, Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        "decision [99]: every app, and no row written"
    );
    Ok(())
}

#[test]
fn owned_machine_of_host_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-owned/document.json"))?;
    let want = Machine { id: machine("box")?, capacity: Capacity::Ssh(Ssh { host: Host::try_new("203.0.113.7")?, user: None }) };
    assert_eq!(environment.machines, vec![want], "decisions [148] and [186]: identity and capacity, `user` absent where the resolver applies `root`");
    assert_eq!(environment.on, None, "decision [99]: its one machine is the resolver's default");
    Ok(())
}

#[test]
fn production_machines_and_placement_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-production/document.json"))?;
    let owned = |name: &str, host: &str, user: &str| -> Result<Machine, Refusal> {
        Ok(Machine { id: machine(name)?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: Some(user.to_owned()) }) })
    };
    assert_eq!(environment.machines, vec![owned("web", "203.0.113.7", "deploy")?, owned("box", "box.example.com", "ops")?], "decision [147]: each machine whole in `machines`");
    assert_eq!((environment.on, environment.servers), (Some(machine("web")?), Vec::new()), "decision [147]: `on` holds an identity");
    assert_eq!((environment.hosting, environment.scheduling), (stated(r#""hosting":"vendor""#)?.hosting, stated(r#""scheduling":"machine""#)?.scheduling), "decision [156]: each word as stated");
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
            serves: Vec::new(),
            keep: Some(Keep { stop: Some(Stop { signal: None, within: Some(Duration::try_from(1.minute())?) }), ..KEEP }),
        },
        Instance {
            part: Part::Postgres,
            id: Id { name: Name::try_new("jobs")? },
            on: None,
            major: None,
            serves: vec![Serve::App(app("resize")?), Serve::Shared(Queue { name: Name::try_new("uploads")? })],
            keep: None,
        },
    ];
    assert_eq!(environment.instances, want, "decisions [143], [153], [172], and [173]: part by its word, `instance:` and its name, and `serves` of apps and named requests");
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
    assert_eq!(environment.routes, want, "decisions [151], [176], and [177]: a zone, a process or a container, and a host and path as stated");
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
        lifetime: None,
        keep: Some(Keep { restart: Some(Restart::Always), ready: Some(Ready::Http(HttpProbe { http: Http { port: None, path: HttpPath::try_new("/health")? }, within: None })), ..KEEP }),
        port: NonZero::new(8080),
        on: Some(machine("box")?),
    };
    assert_eq!(environment.containers, vec![search], "decisions [154] and [196]: `on` and `port` of a container");
    let exporter = Daemon {
        id: Id { name: Name::try_new("exporter")? },
        command: nev!["exporter".to_owned()],
        binary: Some(Binary::File("./bin/exporter".to_owned())),
        scope: None,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: None,
        after: Vec::new(),
        logs: None,
        keep: Some(Keep {
            restart: Some(Restart::Always),
            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: Some(Duration::try_from(30.seconds())?) })),
            ..KEEP
        }),
        on: Some(machine("box")?),
    };
    assert_eq!(environment.daemons, vec![exporter], "decision [154]: `on` of a daemon, the second sketch of `SHAPE.md` section 03.4");
    Ok(())
}

#[test]
fn fleet_under_a_cluster_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = golden(include_str!("../fixtures/environment-fleet/document.json"))?;
    let owned = |name: &str, host: &str, user: Option<&str>| -> Result<Machine, Refusal> {
        Ok(Machine { id: machine(name)?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: user.map(str::to_owned) }) })
    };
    let machines = vec![owned("one", "10.0.0.1", None)?, owned("two", "two.fleet.example", Some("ops"))?, owned("three", "2001:db8::3", None)?];
    assert_eq!((environment.machines, environment.on, environment.servers), (machines, None, vec![machine("one")?]), "decision [147]: `servers` holds identities");
    assert_eq!((environment.hosting, environment.scheduling), (stated(r#""hosting":"self""#)?.hosting, stated(r#""scheduling":"cluster""#)?.scheduling), "decision [156]: the shape holds `'cluster'`");
    let sessions = Instance { part: Part::Cache, id: Id { name: Name::try_new("sessions")? }, on: Some(machine("two")?), major: None, serves: Vec::new(), keep: None };
    assert_eq!(environment.instances, vec![sessions], "decision [173]: a part by its request word");
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: None,
        env: BTreeMap::new(),
        lifetime: Some(Lifetime::Stable),
        keep: None,
        port: NonZero::new(7700),
        on: Some(machine("two")?),
    };
    assert_eq!(environment.containers, vec![search], "decision [154]: `on` of a container, a required node under a cluster");
    let placed_on = environment.daemons.into_iter().map(|daemon| (daemon.id, daemon.on)).collect::<Vec<_>>();
    assert_eq!(placed_on, vec![(Id { name: Name::try_new("exporter")? }, Some(machine("three")?))], "decision [155]: a daemon under a cluster names its node");
    Ok(())
}

// --- [ACCEPTED]

#[test]
fn hosting_words_decode_apart_and_unstated_hosting_is_absent() -> Result<(), String> {
    let hosting = |fields: &str| stated(fields).map(|environment| environment.hosting);
    let (own, vendor) = (hosting(r#""hosting":"self""#)?, hosting(r#""hosting":"vendor""#)?);
    assert!(own.is_some() && vendor.is_some() && own != vendor, "decision [156]: `self` and `vendor` each decode, to two values: {own:?}, {vendor:?}");
    assert_eq!(hosting(r#""machines":[]"#)?, None, "decision [156]: absent when unstated, where the resolver applies `'self'`");
    Ok(())
}

#[test]
fn scheduling_words_decode_apart_and_unstated_scheduling_is_absent() -> Result<(), String> {
    let scheduling = |fields: &str| stated(fields).map(|environment| environment.scheduling);
    let (per_machine, cluster) = (scheduling(r#""scheduling":"machine""#)?, scheduling(r#""scheduling":"cluster""#)?);
    assert!(per_machine.is_some() && cluster.is_some() && per_machine != cluster, "decision [156]: `machine` and `cluster` each decode, to two values: {per_machine:?}, {cluster:?}");
    assert_eq!(scheduling(r#""machines":[]"#)?, None, "decision [156]: absent when unstated, where the resolver applies `'machine'`");
    Ok(())
}

#[test]
fn empty_machines_decodes_as_machines_left_out() -> Result<(), String> {
    assert_eq!(fault(&production(r#""machines":[]"#))?.environments, fault(BARE)?.environments, "decision [166]: `\"machines\": []` equals `machines` left out");
    Ok(())
}

#[rstest]
#[case::address_of_four_numbers(r#"{"host":"203.0.113.7"}"#, "203.0.113.7", None)]
#[case::address_of_ipv6(r#"{"host":"2001:db8::7"}"#, "2001:db8::7", None)]
#[case::host_name_and_user(r#"{"host":"box.example.com","user":"deploy"}"#, "box.example.com", Some("deploy"))]
#[case::host_name_of_one_label(r#"{"host":"box"}"#, "box", None)]
#[case::label_opening_with_a_digit(r#"{"host":"1box.example.com"}"#, "1box.example.com", None)]
#[case::user_root_as_stated(r#"{"host":"box","user":"root"}"#, "box", Some("root"))]
fn owned_machine_decodes_as_written(#[case] ssh: &str, #[case] host: &str, #[case] user: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let want = Machine { id: machine("box")?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: user.map(str::to_owned) }) };
    assert_eq!(stated(&format!(r#""machines":[{{"id":"machine:box","capacity":{{"ssh":{ssh}}}}}]"#))?.machines, vec![want], "decision [186]: ssh {ssh}");
    Ok(())
}

#[rstest]
#[case::postgres("postgres", Part::Postgres)]
#[case::bucket("bucket", Part::Bucket)]
#[case::cache("cache", Part::Cache)]
#[case::stream("stream", Part::Stream)]
fn instance_part_decodes_from_its_request_word(#[case] word: &str, #[case] want: Part) -> Result<(), String> {
    let parts = stated(&format!(r#""instances":[{{"part":"{word}","id":"instance:main"}}]"#))?.instances.into_iter().map(|instance| instance.part).collect::<Vec<_>>();
    assert_eq!(parts, vec![want], "decision [173]: the request builder's word, {word}");
    Ok(())
}

#[rstest]
#[case::apex(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#, None, None)]
#[case::one_label(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www"}"#, Some("www"), None)]
#[case::labels_under_the_zone(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"api.v2"}"#, Some("api.v2"), None)]
#[case::label_opening_with_a_digit(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"2fa"}"#, Some("2fa"), None)]
#[case::root_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"/"}"#, None, Some("/"))]
#[case::host_and_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www","path":"/shop"}"#, Some("www"), Some("/shop"))]
fn route_decodes_with_host_and_path_as_written(#[case] route: &str, #[case] host: Option<&str>, #[case] path: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let want = Route { zone: zone("example.com")?, target: Target::Process(portfolio("web")?), host: host.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()? };
    assert_eq!(stated(&format!(r#""routes":[{route}]"#))?.routes, vec![want], "decision [176]: route {route}");
    Ok(())
}

#[rstest]
#[case::lowest_port(r#""port":1"#, NonZero::new(1), None)]
#[case::highest_port(r#""port":65535"#, NonZero::new(65_535), None)]
#[case::on_a_machine(r#""on":"machine:web""#, None, Some("web"))]
fn container_of_an_environment_decodes_with_port_and_on_as_written(#[case] field: &str, #[case] port: Option<NonZero<u16>>, #[case] on: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""machines":[@web],"containers":[{{"id":"container:search","image":"<image>",{field}}}]"#);
    let placed = stated(&fields)?.containers.into_iter().map(|container| (container.port, container.on)).collect::<Vec<_>>();
    assert_eq!(placed, vec![(port, on.map(machine).transpose()?)], "decisions [154] and [196]: {fields}");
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
#[case::zone_of_two_labels("zone:example.com", "example.com")]
#[case::zone_of_a_label_opening_with_a_digit("zone:1password.com", "1password.com")]
#[case::zone_of_one_label("zone:example", "example")]
#[case::zone_of_inner_hyphens("zone:my-shop.co.uk", "my-shop.co.uk")]
fn zone_reads_its_kind_and_domain(#[case] text: &str, #[case] domain: &str) -> Result<(), Refusal> {
    assert_eq!(text.parse::<Zone>()?, zone(domain)?, "decision [142]: `zone:` and labels joined by `.`");
    Ok(())
}

#[rstest]
#[case::label_of_sixty_three(&format!("{}.example", "a".repeat(63)))]
#[case::two_hundred_fifty_three_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)))]
#[case::digits_alone("203.0.113")]
#[case::inner_hyphens("a-b--c.example")]
fn domain_within_the_rule_is_kept_unchanged(#[case] domain: &str) -> Result<(), Refusal> {
    assert_eq!(Domain::try_new(domain)?.as_ref(), domain, "decision [142]: labels of 63 at most, 253 in all");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::label_of_sixty_four(&format!("{}.example", "a".repeat(64)))]
#[case::two_hundred_fifty_four_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(62)))]
#[case::capital("Example.com")]
#[case::underscore("my_shop.example")]
#[case::label_opening_with_a_hyphen("-shop.example")]
#[case::label_closing_with_a_hyphen("shop-.example")]
#[case::empty_label("shop..example")]
#[case::trailing_dot("shop.example.")]
#[case::leading_dot(".shop.example")]
#[case::space("shop example")]
#[case::non_ascii("shöp.example")]
fn domain_outside_the_rule_is_refused_as_written(#[case] domain: &str) {
    assert_eq!(Domain::try_new(domain).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }), "decision [142]: domain {domain:?}");
}

#[rstest]
#[case::without_its_kind("example.com")]
#[case::of_another_kind("domain:example.com")]
#[case::kind_capitalized("Zone:example.com")]
#[case::refused_domain("zone:Example.com")]
#[case::no_domain("zone:")]
fn zone_of_another_kind_or_domain_is_refused_as_written(#[case] text: &str) {
    assert_eq!(text.parse::<Zone>().map(|_| ()), Err(Refusal::Value { rule: Rule::Zone, found: text.to_owned() }), "decision [142]: zone {text:?}");
}

#[rstest]
#[case::address_of_four_numbers("203.0.113.7")]
#[case::address_of_ipv6("2001:db8::7")]
#[case::address_of_ipv6_holding_four_numbers("::ffff:203.0.113.7")]
#[case::host_name("box.example.com")]
#[case::host_name_of_one_label("box")]
#[case::label_of_sixty_three(&format!("{}.example", "a".repeat(63)))]
fn host_within_the_rule_is_kept_unchanged(#[case] host: &str) -> Result<(), Refusal> {
    assert_eq!(Host::try_new(host)?.as_ref(), host, "decision [186]: an IP address or a host name by the domain label rule");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::with_a_port("box.example.com:22")]
#[case::ipv6_in_brackets("[2001:db8::7]")]
#[case::ipv6_with_a_zone_index("fe80::1%eth0")]
#[case::capital("Box.example.com")]
#[case::underscore("box_1.example.com")]
#[case::trailing_dot("box.example.com.")]
#[case::label_of_sixty_four(&format!("{}.example", "a".repeat(64)))]
#[case::user_before_the_host("deploy@box.example.com")]
#[case::scheme_before_the_host("ssh://box.example.com")]
fn host_outside_the_rule_is_refused_as_written(#[case] host: &str) {
    assert_eq!(Host::try_new(host).map(|_| ()), Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }), "decision [186]: host {host:?}");
}

// --- [REFUSED]

#[rstest]
#[case::environments_as_a_map(r#"{"production":{}}"#, "environments")]
#[case::environment_without_identity(r#"[{"hosting":"self"}]"#, "environments[0]")]
#[case::identity_of_another_kind(r#"[{"id":"machine:production"}]"#, "environments[0].id")]
#[case::identity_without_its_kind(r#"[{"id":"production"}]"#, "environments[0].id")]
#[case::identity_with_a_refused_name(r#"[{"id":"environment:Production"}]"#, "environments[0].id")]
#[case::second_environment_at_its_index(r#"[{"id":"environment:production"},{"id":"environment:staging","hosting":"hosted"}]"#, "environments[1].hosting")]
fn refused_environment_is_named_by_its_path(#[case] environments: &str, #[case] path: &str) {
    assert_eq!(fault(environments).map(|_| ()), Err(path.to_owned()), "environments: {environments}");
}

#[rstest]
#[case::field_an_environment_does_not_hold(r#""region":"fsn1""#, "environments[0].region")]
#[case::hosting_outside_its_words(r#""hosting":"hosted""#, "environments[0].hosting")]
#[case::hosting_capitalized(r#""hosting":"Self""#, "environments[0].hosting")]
#[case::scheduling_outside_its_words(r#""scheduling":"kubernetes""#, "environments[0].scheduling")]
#[case::scheduling_of_docker(r#""scheduling":"docker""#, "environments[0].scheduling")]
#[case::machine_by_identity_alone(r#""machines":["machine:web"]"#, "environments[0].machines[0]")]
#[case::on_holding_a_whole_machine(r#""machines":[@web],"on":@web"#, "environments[0].on")]
#[case::on_of_another_kind(r#""machines":[@web],"on":"container:web""#, "environments[0].on")]
#[case::on_as_a_list(r#""machines":[@web],"on":["machine:web"]"#, "environments[0].on")]
#[case::server_holding_a_whole_machine(r#""machines":[@web],"scheduling":"cluster","servers":[@web]"#, "environments[0].servers[0]")]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps")]
#[case::app_without_its_kind(r#""apps":["portfolio"]"#, "environments[0].apps[0]")]
#[case::app_of_another_kind(r#""apps":["container:portfolio"]"#, "environments[0].apps[0]")]
#[case::lifetime_of_an_environment(r#""lifetime":"stable""#, "environments[0].lifetime")]
fn refused_environment_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_eq!(fault(&production(fields)).map(|_| ()), Err(path.to_owned()), "production: {fields}");
}

#[rstest]
#[case::without_capacity(r#"{"id":"machine:web"}"#, "")]
#[case::without_identity(r#"{"capacity":{"ssh":{"host":"203.0.113.7"}}}"#, "")]
#[case::identity_of_another_kind(r#"{"id":"environment:web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#, ".id")]
#[case::identity_with_a_refused_name(r#"{"id":"machine:Web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#, ".id")]
#[case::form_in_place_of_capacity(r#"{"id":"machine:web","form":{"ssh":{"host":"203.0.113.7"}}}"#, ".form")]
#[case::service_on_a_machine(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}},"services":["postgres"]}"#, ".services")]
#[case::capacity_outside_its_forms(r#"{"id":"machine:web","capacity":{"vps":{"host":"203.0.113.7"}}}"#, ".capacity")]
#[case::capacity_of_no_form(r#"{"id":"machine:web","capacity":{}}"#, ".capacity")]
#[case::ssh_as_a_bare_word(r#"{"id":"machine:web","capacity":"ssh"}"#, ".capacity")]
#[case::ssh_without_host(r#"{"id":"machine:web","capacity":{"ssh":{"user":"deploy"}}}"#, ".capacity.ssh")]
#[case::ssh_with_a_port(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","port":22}}}"#, ".capacity.ssh.port")]
#[case::ssh_with_a_key(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","key":"~/.ssh/id_ed25519"}}}"#, ".capacity.ssh.key")]
#[case::host_with_a_port(r#"{"id":"machine:web","capacity":{"ssh":{"host":"box.example.com:22"}}}"#, ".capacity.ssh.host")]
#[case::host_capitalized(r#"{"id":"machine:web","capacity":{"ssh":{"host":"Box.example.com"}}}"#, ".capacity.ssh.host")]
#[case::host_empty(r#"{"id":"machine:web","capacity":{"ssh":{"host":""}}}"#, ".capacity.ssh.host")]
#[case::host_as_a_number(r#"{"id":"machine:web","capacity":{"ssh":{"host":3405803783}}}"#, ".capacity.ssh.host")]
#[case::user_as_a_number(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","user":0}}}"#, ".capacity.ssh.user")]
fn refused_machine_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""machines":[{row}]"#))).map(|_| ()), Err(format!("environments[0].machines[0]{path}")), "machine: {row}");
}

#[rstest]
#[case::without_part(r#"{"id":"instance:main"}"#, "")]
#[case::without_identity(r#"{"part":"postgres"}"#, "")]
#[case::part_of_a_member(r#"{"part":"valkey","id":"instance:main"}"#, ".part")]
#[case::part_of_a_called_request(r#"{"part":{"postgres":{}},"id":"instance:main"}"#, ".part")]
#[case::part_of_a_builder_that_is_no_request(r#"{"part":"setting","id":"instance:main"}"#, ".part")]
#[case::part_capitalized(r#"{"part":"Postgres","id":"instance:main"}"#, ".part")]
#[case::identity_of_another_kind(r#"{"part":"postgres","id":"container:main"}"#, ".id")]
#[case::identity_without_its_kind(r#"{"part":"postgres","id":"main"}"#, ".id")]
#[case::lifetime_of_an_instance(r#"{"part":"postgres","id":"instance:main","lifetime":"ephemeral"}"#, ".lifetime")]
#[case::major_zero(r#"{"part":"postgres","id":"instance:main","major":0}"#, ".major")]
#[case::major_negative(r#"{"part":"postgres","id":"instance:main","major":-19}"#, ".major")]
#[case::major_of_a_fraction(r#"{"part":"postgres","id":"instance:main","major":19.1}"#, ".major")]
#[case::major_as_text(r#"{"part":"postgres","id":"instance:main","major":"19"}"#, ".major")]
#[case::on_holding_a_whole_machine(r#"{"part":"postgres","id":"instance:main","on":@web}"#, ".on")]
#[case::serves_an_app_without_its_kind(r#"{"part":"postgres","id":"instance:main","serves":["portfolio"]}"#, ".serves[0]")]
#[case::serves_a_container(r#"{"part":"postgres","id":"instance:main","serves":["container:search"]}"#, ".serves[0]")]
#[case::serves_an_unnamed_request(r#"{"part":"postgres","id":"instance:main","serves":["queue"]}"#, ".serves[0]")]
#[case::keep_outside_its_words(r#"{"part":"postgres","id":"instance:main","keep":{"restart":"sometimes"}}"#, ".keep.restart")]
#[case::field_an_instance_does_not_hold(r#"{"part":"postgres","id":"instance:main","port":5432}"#, ".port")]
fn refused_instance_is_named_by_its_path(#[case] instance: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""machines":[@web],"instances":[{instance}]"#))).map(|_| ()), Err(format!("environments[0].instances[0]{path}")), "instance: {instance}");
}

#[rstest]
#[case::process_as_text(r#"{"process":"portfolio.work","machine":"machine:web"}"#, ".process")]
#[case::process_without_its_app(r#"{"process":{"process":"work"},"machine":"machine:web"}"#, ".process")]
#[case::process_without_its_name(r#"{"process":{"app":"app:portfolio"},"machine":"machine:web"}"#, ".process")]
#[case::process_of_an_app_of_another_kind(r#"{"process":{"app":"container:portfolio","process":"work"},"machine":"machine:web"}"#, ".process.app")]
#[case::process_with_a_refused_name(r#"{"process":{"app":"app:portfolio","process":"Work"},"machine":"machine:web"}"#, ".process.process")]
#[case::process_with_a_field_it_does_not_hold(r#"{"process":{"app":"app:portfolio","process":"work","port":3000},"machine":"machine:web"}"#, ".process.port")]
#[case::machine_held_whole(r#"{"process":{"app":"app:portfolio","process":"work"},"machine":@web}"#, ".machine")]
#[case::without_machine(r#"{"process":{"app":"app:portfolio","process":"work"}}"#, "")]
#[case::row_with_an_identity(r#"{"id":"place:work","process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}"#, ".id")]
fn refused_place_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""machines":[@web],"place":[{row}]"#))).map(|_| ()), Err(format!("environments[0].place[0]{path}")), "place: {row}");
}

#[rstest]
#[case::without_zone(r#"{"target":{"app":"app:portfolio","process":"web"}}"#, "")]
#[case::without_target(r#"{"zone":"zone:example.com"}"#, "")]
#[case::zone_without_its_kind(r#"{"zone":"example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::zone_with_a_refused_domain(r#"{"zone":"zone:Example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::zone_held_whole(r#"{"zone":{"cloudflare.zone":{"id":"zone:example.com"}},"target":{"app":"app:portfolio","process":"web"}}"#, ".zone")]
#[case::target_an_app(r#"{"zone":"zone:example.com","target":"app:portfolio"}"#, ".target")]
#[case::target_a_number(r#"{"zone":"zone:example.com","target":3000}"#, ".target")]
#[case::target_process_without_its_name(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio"}}"#, ".target")]
#[case::target_process_with_a_refused_name(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"Web"}}"#, ".target.process")]
#[case::target_process_of_an_app_of_another_kind(r#"{"zone":"zone:example.com","target":{"app":"daemon:portfolio","process":"web"}}"#, ".target.app")]
#[case::host_capitalized(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"WWW"}"#, ".host")]
#[case::host_empty(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":""}"#, ".host")]
#[case::host_with_an_underscore(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"my_shop"}"#, ".host")]
#[case::host_with_a_port(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www:443"}"#, ".host")]
#[case::path_without_slash(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":"shop"}"#, ".path")]
#[case::path_empty(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"path":""}"#, ".path")]
#[case::health_path(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"health":"/health"}"#, ".health")]
#[case::access_policy(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"access":"private"}"#, ".access")]
#[case::row_with_an_identity(r#"{"id":"route:web","zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#, ".id")]
fn refused_route_is_named_by_its_path(#[case] route: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""routes":[{route}]"#))).map(|_| ()), Err(format!("environments[0].routes[0]{path}")), "route: {route}");
}

#[rstest]
#[case::without_values(r#"{"app":"app:portfolio"}"#, "")]
#[case::without_app(r#"{"values":{"logLevel":"warn"}}"#, "")]
#[case::app_of_another_kind(r#"{"app":"machine:portfolio","values":{"logLevel":"warn"}}"#, ".app")]
#[case::values_as_a_list(r#"{"app":"app:portfolio","values":["warn"]}"#, ".values")]
#[case::value_of_a_number(r#"{"app":"app:portfolio","values":{"logLevel":3}}"#, ".values.logLevel")]
#[case::value_of_null(r#"{"app":"app:portfolio","values":{"logLevel":null}}"#, ".values.logLevel")]
#[case::value_as_a_setting(r#"{"app":"app:portfolio","values":{"logLevel":{"setting":"warn"}}}"#, ".values.logLevel")]
#[case::key_with_an_underscore(r#"{"app":"app:portfolio","values":{"log_level":"warn"}}"#, ".values.log_level")]
#[case::key_repeated(r#"{"app":"app:portfolio","values":{"logLevel":"warn","logLevel":"error"}}"#, ".values")]
fn refused_set_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_eq!(fault(&production(&format!(r#""settings":[{row}]"#))).map(|_| ()), Err(format!("environments[0].settings[0]{path}")), "set: {row}");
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
    assert_eq!(fault(&production(fields)).map(|_| ()), Err(path.to_owned()), "production: {fields}");
}

#[rstest]
#[case::on(r#"{"on":"machine:web"}"#, "local.on")]
#[case::instances(r#"{"instances":[{"part":"postgres","id":"instance:main"}]}"#, "local.instances")]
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
#[case::machine_twice_in_one_list(r#"[{"id":"environment:production","machines":[@web,@web]}]"#, Kind::Machine, "web")]
#[case::machine_in_two_environments(r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[@web]}]"#, Kind::Machine, "web")]
#[case::machine_of_one_name_and_two_capacities_in_two_environments(
    r#"[{"id":"environment:production","machines":[@web]},{"id":"environment:staging","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.99"}}}]}]"#,
    Kind::Machine,
    "web"
)]
#[case::container_twice_in_one_environment(
    r#"[{"id":"environment:production","containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<other>"}]}]"#,
    Kind::Container,
    "search"
)]
#[case::daemon_twice_in_one_environment(r#"[{"id":"environment:production","daemons":[{"id":"daemon:exporter","command":["a"]},{"id":"daemon:exporter","command":["b"]}]}]"#, Kind::Daemon, "exporter")]
#[case::instance_twice_in_one_environment_of_two_parts(
    r#"[{"id":"environment:production","instances":[{"part":"postgres","id":"instance:main"},{"part":"cache","id":"instance:main"}]}]"#,
    Kind::Instance,
    "main"
)]
fn one_identity_declared_twice_in_its_scope_is_refused_by_its_kind_and_name(#[case] environments: &str, #[case] kind: Kind, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(environments)?, Some(nev![Refusal::Repeated { kind, name: Name::try_new(name)? }]), "decisions [141], [143], [144], and [158]: {environments}");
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

#[test]
fn environment_named_local_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(r#"[{"id":"environment:local"}]"#)?, Some(nev![Refusal::Reserved { environment: Id { name: Name::try_new("local")? } }]), "decision [145]");
    assert_eq!(broken(r#"[{"id":"environment:locale"}]"#)?, None, "decision [145]: the name `local` alone");
    Ok(())
}

#[rstest]
#[case::container(r#"{"containers":[{"id":"container:search","image":"<image>","on":"machine:web"}]}"#, Kind::Container, "search")]
#[case::daemon(r#"{"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:web"}]}"#, Kind::Daemon, "exporter")]
fn thing_of_local_placed_on_a_machine_is_refused_by_its_identity(#[case] local: &str, #[case] kind: Kind, #[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let refusals = broken_under(Some(ACCOUNT), Some(local), &production(r#""machines":[@web]"#))?;
    assert_eq!(refusals, Some(nev![Refusal::LocalOn { kind, name: Name::try_new(name)? }]), "decision [154]: `on` in `local`, though the machine it names exists: {local}");
    Ok(())
}

#[rstest]
#[case::on_of_the_environment(r#""machines":[@web],"on":"machine:far""#)]
#[case::server(r#""machines":[@web],"scheduling":"cluster","servers":["machine:far"]"#)]
#[case::place_row(r#""machines":[@web],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:far"}]"#)]
#[case::on_of_an_instance(r#""machines":[@web],"instances":[{"part":"postgres","id":"instance:main","on":"machine:far"}]"#)]
#[case::on_of_a_container(r#""machines":[@web],"containers":[{"id":"container:search","image":"<image>","on":"machine:far"}]"#)]
#[case::on_of_a_daemon(r#""machines":[@web],"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:far"}]"#)]
#[case::on_of_an_environment_of_no_machine(r#""on":"machine:far""#)]
fn field_naming_a_machine_outside_its_environment_is_refused_by_both(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::Unlisted { environment: named_production()?, machine: machine("far")? }]), "decisions [147] and [158]: production {fields}");
    Ok(())
}

#[rstest]
#[case::on_of_the_environment(r#""machines":[@web,@far],"on":"machine:far""#)]
#[case::server(r#""machines":[@web,@far],"scheduling":"cluster","servers":["machine:far"]"#)]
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
    assert_eq!(
        broken(environments)?,
        Some(nev![Refusal::Unlisted { environment: named_production()?, machine: machine("far")? }]),
        "decision [147]: an environment's own `machines` is a machine's one home: {environments}"
    );
    Ok(())
}

#[rstest]
#[case::two(r#""machines":[@one,@two],"scheduling":"cluster","servers":["machine:one","machine:two"]"#, 2)]
#[case::four(r#""machines":[@one,@two,@three,@far],"scheduling":"cluster","servers":["machine:one","machine:two","machine:three","machine:far"]"#, 4)]
fn even_count_of_servers_is_refused_by_its_environment(#[case] fields: &str, #[case] count: usize) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::Servers { environment: named_production()?, count }]), "decision [158]: production {fields}");
    Ok(())
}

#[test]
fn servers_under_a_stated_machine_scheduling_is_refused_by_its_environment() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@one],"scheduling":"machine","servers":["machine:one"]"#;
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::Unclustered { environment: named_production()? }]), "decision [158]: production {fields}");
    Ok(())
}

#[rstest]
#[case::servers_with_scheduling_unstated(r#""machines":[@one],"servers":["machine:one"]"#)]
#[case::on_with_scheduling_unstated(r#""machines":[@one],"on":"machine:one""#)]
#[case::on_under_a_stated_machine_scheduling(r#""machines":[@one],"scheduling":"machine","on":"machine:one""#)]
#[case::ephemeral_container_with_scheduling_unstated(r#""containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral"}]"#)]
#[case::expiring_container_under_a_stated_machine_scheduling(r#""scheduling":"machine","containers":[{"id":"container:scratch","image":"<image>","lifetime":{"expiring":{"time":"2d"}}}]"#)]
#[case::stable_container_under_a_cluster(r#""machines":[@one],"scheduling":"cluster","containers":[{"id":"container:search","image":"<image>","lifetime":"stable"}]"#)]
#[case::daemon_with_no_on_with_scheduling_unstated(r#""machines":[@one],"daemons":[{"id":"daemon:exporter","command":["exporter"]}]"#)]
#[case::daemon_on_a_node_under_a_cluster(r#""machines":[@one],"scheduling":"cluster","daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:one"}]"#)]
#[case::one_server_under_a_cluster(r#""machines":[@one,@two,@three],"scheduling":"cluster","servers":["machine:one"]"#)]
#[case::cluster_of_several_machines_and_no_servers(r#""machines":[@one,@two,@three],"scheduling":"cluster""#)]
fn rule_of_a_scheduling_reads_only_what_its_writer_stated(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decision [157]: a rule that reads a default is the resolver's: production {fields}");
    Ok(())
}

#[test]
fn on_of_an_environment_under_a_stated_cluster_is_refused_by_its_environment() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@one],"scheduling":"cluster","on":"machine:one""#;
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::Clustered { environment: named_production()? }]), "decision [159]: production {fields}");
    Ok(())
}

#[test]
fn ephemeral_container_under_a_stated_cluster_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""scheduling":"cluster","containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral"}]"#;
    let want = Refusal::Lifetime { environment: named_production()?, container: Id { name: Name::try_new("scratch")? }, lifetime: Lifetime::Ephemeral };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [159]: production {fields}");
    Ok(())
}

#[test]
fn expiring_container_under_a_stated_cluster_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""scheduling":"cluster","containers":[{"id":"container:scratch","image":"<image>","lifetime":{"expiring":{"time":"2d"}}}]"#;
    let lifetime = Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: None };
    let want = Refusal::Lifetime { environment: named_production()?, container: Id { name: Name::try_new("scratch")? }, lifetime };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [159]: production {fields}");
    Ok(())
}

#[test]
fn daemon_with_no_on_under_a_stated_cluster_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""machines":[@one],"scheduling":"cluster","daemons":[{"id":"daemon:exporter","command":["exporter"]}]"#;
    let want = Refusal::Unplaced { environment: named_production()?, daemon: Id { name: Name::try_new("exporter")? } };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decision [155]: production {fields}");
    Ok(())
}

#[rstest]
#[case::in_apps(r#""apps":["app:shop"]"#)]
#[case::in_serves(r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:shop"]}]"#)]
fn app_the_backend_does_not_declare_is_refused_by_its_environment(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::Unknown { environment: named_production()?, app: app("shop")? }]), "decision [160]: production {fields}");
    Ok(())
}

#[test]
fn set_row_of_an_app_the_backend_does_not_declare_is_refused_by_that_app() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#;
    let got = broken(&production(fields))?.map_or_default(Vec::from);
    let want = Refusal::Unknown { environment: named_production()?, app: app("shop")? };
    assert!(got.contains(&want), "decision [160], whatever it refuses of the keys an undeclared app cannot state: got {got:?}");
    Ok(())
}

#[rstest]
#[case::app_apps_leaves_out(r#""machines":[@web],"apps":["app:docs"],"place":[{"process":{"app":"app:portfolio","process":"work"},"machine":"machine:web"}]"#, "work", Unplaceable::Excluded)]
#[case::process_its_app_does_not_declare(r#""machines":[@web],"place":[{"process":{"app":"app:portfolio","process":"cron"},"machine":"machine:web"}]"#, "cron", Unplaceable::Undeclared)]
fn place_row_of_a_process_the_environment_does_not_run_is_refused_by_its_fields(#[case] fields: &str, #[case] process: &str, #[case] reason: Unplaceable) -> Result<(), Box<dyn core::error::Error>> {
    let want = Refusal::Place { environment: named_production()?, process: portfolio(process)?, machine: machine("web")?, reason };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [146] and [160]: production {fields}");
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
#[case::zone_the_account_lacks(r#""routes":[{"zone":"zone:example.net","target":{"app":"app:portfolio","process":"web"}}]"#, "example.net", "web", Unrouted::Zone)]
#[case::process_with_no_port(r#""routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"work"}}]"#, "example.com", "work", Unrouted::Port)]
fn route_to_a_process_is_refused_by_its_fields(#[case] fields: &str, #[case] domain: &str, #[case] process: &str, #[case] reason: Unrouted) -> Result<(), Box<dyn core::error::Error>> {
    let want = Refusal::Route { environment: named_production()?, zone: zone(domain)?, target: Target::Process(portfolio(process)?), host: None, path: None, reason };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [146] and [161]: production {fields}");
    Ok(())
}

#[rstest]
#[case::container_declared_nowhere(r#""routes":[{"zone":"zone:example.com","target":"container:search","host":"search"}]"#, Unrouted::Container)]
#[case::container_with_no_port(r#""containers":[{"id":"container:search","image":"<image>"}],"routes":[{"zone":"zone:example.com","target":"container:search","host":"search"}]"#, Unrouted::Port)]
fn route_to_a_container_is_refused_by_its_fields(#[case] fields: &str, #[case] reason: Unrouted) -> Result<(), Box<dyn core::error::Error>> {
    let target = Target::Container(Id { name: Name::try_new("search")? });
    let want = Refusal::Route { environment: named_production()?, zone: zone("example.com")?, target, host: Some(Domain::try_new("search")?), path: None, reason };
    assert_eq!(broken(&production(fields))?, Some(nev![want]), "decisions [161] and [196]: production {fields}");
    Ok(())
}

#[test]
fn route_to_a_container_of_another_environment_is_refused_by_its_fields() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","routes":[{"zone":"zone:example.com","target":"container:search"}]},
        {"id":"environment:staging","containers":[{"id":"container:search","image":"<image>","port":7700}]}
    ]"#;
    let target = Target::Container(Id { name: Name::try_new("search")? });
    let want = Refusal::Route { environment: named_production()?, zone: zone("example.com")?, target, host: None, path: None, reason: Unrouted::Container };
    assert_eq!(broken(environments)?, Some(nev![want]), "decisions [161] and [177]: a route's container sits in its environment");
    Ok(())
}

#[test]
fn route_to_a_container_of_local_alone_is_refused_by_its_fields() -> Result<(), Box<dyn core::error::Error>> {
    let local = r#"{"containers":[{"id":"container:search","image":"<image>","port":7700}]}"#;
    let target = Target::Container(Id { name: Name::try_new("search")? });
    let want = Refusal::Route { environment: named_production()?, zone: zone("example.com")?, target, host: None, path: None, reason: Unrouted::Container };
    let refusals = broken_under(Some(ACCOUNT), Some(local), &production(r#""routes":[{"zone":"zone:example.com","target":"container:search"}]"#))?;
    assert_eq!(refusals, Some(nev![want]), "decisions [144] and [161]: `local` is an environment of its own");
    Ok(())
}

#[rstest]
#[case::process_with_a_port(r#""routes":[{"zone":"zone:example.org","target":{"app":"app:portfolio","process":"web"}}]"#)]
#[case::container_with_a_port(r#""containers":[{"id":"container:search","image":"<image>","port":7700}],"routes":[{"zone":"zone:example.com","target":"container:search"}]"#)]
fn route_to_a_port_of_its_environment_under_a_zone_of_the_account_is_kept(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decisions [161] and [196]: production {fields}");
    Ok(())
}

#[rstest]
#[case::apex_twice(r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"}}"#, r#"{"zone":"zone:example.com","target":"container:search"}"#, None, None)]
#[case::host_and_path_twice(
    r#"{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"web"},"host":"www","path":"/shop"}"#,
    r#"{"zone":"zone:example.com","target":"container:search","host":"www","path":"/shop"}"#,
    Some("www"),
    Some("/shop")
)]
fn two_routes_of_one_zone_host_and_path_are_refused_once_by_them(
    #[case] first: &str,
    #[case] second: &str,
    #[case] host: Option<&str>,
    #[case] path: Option<&str>,
) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>","port":7700}}],"routes":[{first},{second}]"#);
    let want = Refusal::Routes { environment: named_production()?, zone: zone("example.com")?, host: host.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()? };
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
#[case::key_its_app_does_not_state(r#"{"app":"app:portfolio","values":{"theme":"dark"}}"#, "portfolio", "theme", Unsettable::Undeclared)]
#[case::key_of_its_needs(r#"{"app":"app:portfolio","values":{"uploads":"inbox"}}"#, "portfolio", "uploads", Unsettable::Undeclared)]
#[case::key_of_an_app_of_no_settings(r#"{"app":"app:docs","values":{"logLevel":"warn"}}"#, "docs", "logLevel", Unsettable::Undeclared)]
#[case::key_of_a_secret(r#"{"app":"app:portfolio","values":{"stripeKey":"sk_live"}}"#, "portfolio", "stripeKey", Unsettable::Secret)]
fn set_row_naming_no_plain_setting_of_its_app_is_refused_by_app_and_key(
    #[case] row: &str,
    #[case] name: &str,
    #[case] key: &str,
    #[case] reason: Unsettable,
) -> Result<(), Box<dyn core::error::Error>> {
    let want = Refusal::Setting { environment: named_production()?, app: app(name)?, key: Key::try_new(key)?, reason };
    assert_eq!(broken(&production(&format!(r#""settings":[{row}]"#)))?, Some(nev![want]), "decision [152]: set {row}");
    Ok(())
}

#[test]
fn second_set_row_of_one_app_is_refused_by_that_app() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#;
    assert_eq!(broken(&production(fields))?, Some(nev![Refusal::SetTwice { environment: named_production()?, app: app("portfolio")? }]), "decision [152]: one row per app");
    Ok(())
}

#[rstest]
#[case::plain_setting(r#""settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]"#)]
#[case::plain_setting_of_empty_text(r#""settings":[{"app":"app:portfolio","values":{"logLevel":""}}]"#)]
fn set_row_of_a_plain_setting_of_its_app_is_kept(#[case] fields: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(broken(&production(fields))?, None, "decision [152]: production {fields}");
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
    let got = broken_under(None, None, &production(r#""machines":[@web]"#))?.map_or_default(Vec::from);
    let want = [Refusal::Store { environment: named_production()? }, Refusal::Secrets { machine: machine("web")? }];
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "decision [162]: no store, and no secret store for an owned machine's key, in any order: got {got:?}");
    Ok(())
}

#[test]
fn environment_with_machines_and_no_store_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let account = format!(r#"{{"secrets":{SECRETS}}}"#);
    assert_eq!(broken_under(Some(&account), None, &production(r#""machines":[@web]"#))?, Some(nev![Refusal::Store { environment: named_production()? }]), "decision [162]: account {account}");
    Ok(())
}

#[test]
fn owned_machines_with_no_secret_store_are_refused_each_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let account = format!(r#"{{"store":{STORE}}}"#);
    let got = broken_under(Some(&account), None, &production(r#""machines":[@web,@box]"#))?.map_or_default(Vec::from);
    let want = [Refusal::Secrets { machine: machine("web")? }, Refusal::Secrets { machine: machine("box")? }];
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "decision [162]: each owned machine, in any order: got {got:?}");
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

#[test]
fn ephemeral_container_of_an_environment_that_restarts_is_refused_by_its_identity() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"always"}}]"#;
    assert_eq!(
        broken(&production(fields))?,
        Some(nev![Refusal::Restarts { container: Id { name: Name::try_new("scratch")? }, restart: Restart::Always }]),
        "`SHAPE.md` section 03.4, in a named environment"
    );
    Ok(())
}

#[test]
fn daemon_after_a_daemon_of_local_alone_is_refused_by_both() -> Result<(), Box<dyn core::error::Error>> {
    let local = r#"{"daemons":[{"id":"daemon:net","command":["net"]}]}"#;
    let fields = r#""daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]"#;
    let want = Refusal::Undeclared { daemon: Id { name: Name::try_new("sync")? }, after: Id { name: Name::try_new("net")? } };
    assert_eq!(broken_under(Some(ACCOUNT), Some(local), &production(fields))?, Some(nev![want]), "decision [144]: `after` names a daemon of its own environment");
    Ok(())
}

#[test]
fn daemons_of_an_environment_after_each_other_are_refused_each() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#""daemons":[{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:a"]}]"#;
    let got = broken(&production(fields))?.map_or_default(Vec::from);
    let want = [Refusal::Cycle { daemon: Id { name: Name::try_new("a")? } }, Refusal::Cycle { daemon: Id { name: Name::try_new("b")? } }];
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "`DESIGN.md` section 08.3, in a named environment, in any order: got {got:?}");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_environment_is_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let environments = r#"[
        {"id":"environment:production","machines":[@web],"on":"machine:far",
         "containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<image>"}],
         "routes":[{"zone":"zone:example.com","target":{"app":"app:portfolio","process":"work"}}],
         "settings":[{"app":"app:portfolio","values":{"stripeKey":"sk_live"}}]},
        {"id":"environment:local"}
    ]"#;
    let production = named_production()?;
    let want = [
        Refusal::Unlisted { environment: production.clone(), machine: machine("far")? },
        Refusal::Repeated { kind: Kind::Container, name: Name::try_new("search")? },
        Refusal::Route { environment: production.clone(), zone: zone("example.com")?, target: Target::Process(portfolio("work")?), host: None, path: None, reason: Unrouted::Port },
        Refusal::Setting { environment: production, app: app("portfolio")?, key: Key::try_new("stripeKey")?, reason: Unsettable::Secret },
        Refusal::Reserved { environment: Id { name: Name::try_new("local")? } },
    ];
    let got = broken(environments)?.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "each rule broken, in any order: got {got:?}");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// A count of servers under a stated cluster is refused exactly when it is even.
    #[test]
    fn every_count_of_servers_is_refused_exactly_when_it_is_even(count in 1_usize..=9) {
        let machines = (1..=count).map(|index| format!(r#"{{"id":"machine:m{index}","capacity":{{"ssh":{{"host":"10.0.0.{index}"}}}}}}"#)).collect::<Vec<_>>().join(",");
        let servers = (1..=count).map(|index| format!(r#""machine:m{index}""#)).collect::<Vec<_>>().join(",");
        let environments = production(&format!(r#""machines":[{machines}],"scheduling":"cluster","servers":[{servers}]"#));
        let want = count.is_multiple_of(2).then(|| named_production().map(|environment| nev![Refusal::Servers { environment, count }])).transpose()?;
        prop_assert_eq!(broken(&environments).map_err(|error| error.to_string()), Ok(want));
    }

    /// Every two labels under the domain label rule, joined by `.`, are a domain kept as written.
    #[test]
    fn every_two_labels_under_the_rule_are_a_domain_kept_as_written(first in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?", second in "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?") {
        let domain = format!("{first}.{second}");
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(domain));
    }

    /// Every label holding a capital or a mark the rule refuses, wherever it sits, makes its domain refused as written.
    #[test]
    fn every_label_holding_a_capital_or_a_mark_is_refused_as_a_domain(head in "[a-z0-9]{0,8}", mark in select(vec!['A', 'Q', 'Z', '_', ' ', '/', ':', '@', '*', '%', '+']), tail in "[a-z0-9]{0,8}") {
        let domain = format!("{head}{mark}{tail}.example");
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain }));
    }

    /// Every IPv4 address is a host of an owned machine, kept as written.
    #[test]
    fn every_ipv4_address_is_a_host_kept_as_written(address in any::<Ipv4Addr>()) {
        let host = address.to_string();
        prop_assert_eq!(Host::try_new(host.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(host));
    }

    /// Every IPv6 address, as Rust writes it, is a host of an owned machine, kept as written.
    #[test]
    fn every_ipv6_address_is_a_host_kept_as_written(address in any::<Ipv6Addr>()) {
        let host = address.to_string();
        prop_assert_eq!(Host::try_new(host.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(host));
    }

    /// Every major from 1 to 65535 is kept as written.
    #[test]
    fn every_major_above_zero_is_kept_as_written(major in 1_u16..=u16::MAX) {
        let majors = stated(&format!(r#""instances":[{{"part":"postgres","id":"instance:main","major":{major}}}]"#))
            .map(|environment| environment.instances.into_iter().map(|instance| instance.major.map(|kept| u64::from(kept.get()))).collect::<Vec<_>>());
        prop_assert_eq!(majors, Ok(vec![Some(u64::from(major))]));
    }

    /// Every port from 1 to 65535 is a container's port, kept as written.
    #[test]
    fn every_port_of_the_range_is_a_containers_port(port in 1_u16..=u16::MAX) {
        let ports = stated(&format!(r#""containers":[{{"id":"container:search","image":"<image>","port":{port}}}]"#))
            .map(|environment| environment.containers.into_iter().map(|container| container.port).collect::<Vec<_>>());
        prop_assert_eq!(ports, Ok(vec![NonZero::new(port)]));
    }
}
