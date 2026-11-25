//! Shapes of an environment: its machines, its rows, and the containers, daemons, and instances it holds decode into the model unchanged, and what a document alone breaks is refused
//! as the relation it breaks, naming its subjects.
//!
//! Rules read only under a stated `'cluster'` wait for the cluster step (decisions [155], [158], [159]), and no test here reads one.

use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::ToSpan as _;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _, nebts, nev};
use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{
    Binary, Capacity, CommandLine, Container, Daemon, DocumentError, Environment, Instance, Logs, Machine, Move, On, Place, Program, Route, Scheduling, Serve, Set, Ssh, Target, Zone,
};
use zirbana_providers::cloudflare;
use zirbana_types::{
    By, Domain, Duration, Field, Form, Host, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Name, Owner, Part, ProcessReference, Ready, Refusal, Restart, Row, Rule, Size, Subject, Thing, ZoneId,
};

use crate::document::{assert_refusals, assert_refused_at, checked, golden, thing};

/// The backend's tailnet and its object storage form, which a backend with machines states (decisions 620 and 621).
const ROOT: &str = r#""network":"tailscale.tailnet","forms":["backblaze.b2"]"#;

/// A document of backend `tools` with these fields of its root, this `local`, and these environments, each `@<name>` written as its machine and
/// each `@com` and `@org` as its zone.
fn backend(root: Option<&str>, local: Option<&str>, environments: &str) -> String {
    /// Apps an environment names: `portfolio` states a process `web` with a port, a process `work` without one, a plain setting, and a secret,
    /// and `docs` states no process.
    const APPS: &str = r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}},
         "settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000},"work":{}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}}
    ]"#;
    /// Owned machines a row writes as `@<name>`, and zones `example.com` and `example.org` as `@com` and `@org`, each held whole where it is written.
    const HELD: [(&str, &str); 8] = [
        ("@com", r#"{"cloudflare.zone":{"id":"zone:example.com"}}"#),
        ("@org", r#"{"cloudflare.zone":{"id":"zone:example.org"}}"#),
        ("@web", r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"}}}"#),
        ("@box", r#"{"id":"machine:box","capacity":{"ssh":{"host":"box.example.com","user":"deploy"}}}"#),
        ("@far", r#"{"id":"machine:far","capacity":{"ssh":{"host":"203.0.113.9"}}}"#),
        ("@one", r#"{"id":"machine:one","capacity":{"ssh":{"host":"10.0.0.1"}}}"#),
        ("@two", r#"{"id":"machine:two","capacity":{"ssh":{"host":"10.0.0.2"}}}"#),
        ("@three", r#"{"id":"machine:three","capacity":{"ssh":{"host":"10.0.0.3"}}}"#),
    ];
    let environments = HELD.iter().fold(environments.to_owned(), |text, (token, held)| text.replace(token, held));
    let stated = [root.map(str::to_owned), local.map(|local| format!(r#""local":{local}"#)), Some(format!(r#""apps":{APPS},"environments":{environments}"#))];
    format!(r#"{{"schema":"<version>","backend":"tools",{}}}"#, stated.into_iter().flatten().collect::<Vec<_>>().join(","))
}

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("{0} environments where the document states one")]
    Environments(usize),
}

/// A document of `ROOT` and these environments.
fn document(environments: &str) -> String { backend(Some(ROOT), None, environments) }

/// One environment `production` under zone `example.com` holding these fields.
fn production(fields: &str) -> String { format!(r#"[{{"id":"environment:production","zone":@com,{fields}}}]"#) }

/// The one environment of a document's text.
fn environment(text: &str) -> Result<Environment, Failure> {
    <[Environment; 1]>::try_from(golden(text)?.environments).map(|[environment]| environment).map_err(|environments| Failure::Environments(environments.len()))
}

/// The one environment of a document of `ROOT` whose environment `production` holds these fields.
fn stated(fields: &str) -> Result<Environment, Failure> { environment(&document(&production(fields))) }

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

/// A machine of this name a project owns, reached at this host as this user.
fn owned(name: &str, host: &str, user: Option<&str>) -> Result<Machine, Refusal> {
    Ok(Machine { id: machine(name)?, capacity: Capacity::Ssh(Ssh { host: Host::try_new(host)?, user: user.map(str::to_owned) }) })
}

/// A zone by its domain.
fn zone(domain: &str) -> Result<ZoneId, Refusal> { Domain::try_new(domain).map(|domain| ZoneId { domain }) }

/// The place row of a thing, as a refusal names it.
fn row(thing: Thing) -> Subject { Subject::from(Row::Place { thing }) }

/// The environment `production`, as a refusal names it.
fn in_production() -> Result<Subject, Refusal> { thing(Kind::Environment, "production") }

/// A route by the address it answers: its zone, its subdomain, and its path.
fn address(domain: &str, subdomain: Option<&str>, path: Option<&str>) -> Result<Subject, Refusal> {
    Ok(Subject::from(Row::Route { zone: zone(domain)?, subdomain: subdomain.map(Domain::try_new).transpose()?, path: path.map(HttpPath::try_new).transpose()? }))
}

/// A subject naming another its scope does not hold.
fn unresolved(subject: Subject, names: Subject, within: Subject) -> Refusal { Refusal::Unresolved { subject, names, within: Box::new(within) } }

// --- [GOLDEN]

#[test]
fn environment_of_identity_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = environment(include_str!("../fixtures/environment-bare/document.json"))?;
    assert_eq!(environment, Environment { id: environment_named("production")?, .. }, "decisions [99], [141], [156], [166], and [373]: `environment:` and its name, no default written, and no row");
    Ok(())
}

#[test]
fn owned_machine_of_host_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let environment = environment(include_str!("../fixtures/environment-owned/document.json"))?;
    assert_eq!(
        environment,
        Environment { id: environment_named("home")?, machines: vec![owned("box", "203.0.113.7", None)?], .. },
        "decisions [148] and [186]: identity and capacity, `user` absent where the resolver applies its own"
    );
    Ok(())
}

/// Each field of the sketch of `SHAPE.md` sections 03.2 and 03.5 as stated: `forms`, `members`, and `backup` left out, a container's lifetime and a
/// daemon's scope at their types' own, and a daemon's logs rotating at 50 MB (`DESIGN.md` section 08.3 row [09]).
#[test]
fn production_environment_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let (search, exporter, main) = (Id { name: Name::try_new("search")? }, Id { name: Name::try_new("exporter")? }, Id { name: Name::try_new("main")? });
    let box_ = || -> Result<Option<On>, Refusal> { Ok(Some(On::Machines(nev![machine("box")?]))) };
    let cloudflare = |domain| -> Result<Zone, Refusal> { Ok(Zone::Cloudflare(cloudflare::Zone { id: zone(domain)? })) };
    let want = Environment {
        id: environment_named("production")?,
        zone: Some(cloudflare("example.com")?),
        label: Some(Name::try_new("live")?),
        machines: vec![owned("web", "203.0.113.7", Some("deploy"))?, owned("box", "box.example.com", Some("ops"))?],
        scheduling: Some(Scheduling::Machine),
        instances: vec![
            Instance { part: Part::Postgres, id: main.clone(), major: NonZero::new(19), r#move: Some(Move::Logical), .. },
            Instance { part: Part::Postgres, id: Id { name: Name::try_new("jobs")? }, serves: Some(nev![Serve::App(app("resize")?), Serve::Shared(Name::try_new("uploads")?)]), .. },
        ],
        apps: Some(nev![app("portfolio")?, app("resize")?]),
        place: vec![
            Place { thing: Thing::Process(portfolio("work")?), on: Some(On::Machines(nev![machine("web")?, machine("box")?])), replicas: NonZero::new(3) },
            Place { thing: Thing::Container(search.clone()), on: box_()?, replicas: None },
            Place { thing: Thing::Daemon(exporter.clone()), on: box_()?, replicas: None },
            Place { thing: Thing::Instance(main), on: box_()?, replicas: None },
            Place { thing: Thing::Part(Part::Bucket), on: Some(On::Form(Form::Backblaze)), replicas: None },
            Place { thing: Thing::Part(Part::Identity), on: None, replicas: None },
        ],
        routes: vec![
            Route { target: Target::Process(portfolio("web")?), .. },
            Route { target: Target::Container(search.clone()), subdomain: Some(Domain::try_new("search")?), .. },
            Route {
                target: Target::Process(portfolio("web")?),
                subdomain: Some(Domain::try_new("www.app")?),
                path: Some(HttpPath::try_new("/portfolio")?),
                timeout: Some(Duration::try_from(1.minute())?),
                zone: Some(cloudflare("example.org")?),
            },
            Route { target: Target::Identity, subdomain: Some(Domain::try_new("login")?), .. },
        ],
        settings: vec![Set { app: app("portfolio")?, values: BTreeMap::from([(Key::try_new("logLevel")?, "warn".to_owned())]) }],
        containers: vec![Container {
            id: search,
            image: "<image>".to_owned(),
            keep: Keep { restart: Some(Restart::Always), ready: Some(Ready::Http(HttpProbe { http: Http { port: None, path: HttpPath::try_new("/health")? }, .. })), ..Keep::default() },
            port: NonZero::new(8080),
            on: (),
            ..
        }],
        daemons: vec![Daemon {
            id: exporter,
            command: CommandLine { program: Program::Bare("exporter".to_owned()), arguments: Vec::new() },
            binary: Binary::File("./bin/exporter".to_owned()),
            scope: None,
            logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }) },
            keep: Keep {
                restart: Some(Restart::Always),
                ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: Duration::try_from(30.seconds())? })),
                ..Keep::default()
            },
            on: (),
            ..
        }],
        ..
    };
    let environment = environment(include_str!("../fixtures/environment-production/document.json"))?;
    assert_eq!(environment, want, "decisions [141] to [177], [196], [373], [374], [386], [623] to [625], and [627]");
    Ok(())
}

#[test]
fn fleet_under_a_cluster_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let (sessions, search) = (Id { name: Name::try_new("sessions")? }, Id { name: Name::try_new("search")? });
    let want = Environment {
        id: environment_named("fleet")?,
        machines: vec![owned("one", "10.0.0.1", None)?, owned("two", "two.fleet.example", Some("ops"))?, owned("three", "2001:db8::3", None)?],
        scheduling: Some(Scheduling::Cluster),
        instances: vec![Instance { part: Part::Cache, id: sessions.clone(), .. }],
        place: vec![
            Place { thing: Thing::Instance(sessions), on: Some(On::Machines(nev![machine("two")?])), replicas: None },
            Place { thing: Thing::Container(search.clone()), on: Some(On::Machines(nev![machine("two")?, machine("three")?])), replicas: NonZero::new(2) },
            Place { thing: Thing::Daemon(Id { name: Name::try_new("exporter")? }), on: None, replicas: None },
        ],
        containers: vec![Container { id: search, image: "<image>".to_owned(), keep: Keep::default(), port: NonZero::new(7700), on: (), .. }],
        daemons: vec![Daemon {
            id: Id { name: Name::try_new("exporter")? },
            command: CommandLine { program: Program::Bare("exporter".to_owned()), arguments: Vec::new() },
            binary: Binary::Present,
            scope: None,
            keep: Keep::default(),
            on: (),
            ..
        }],
        ..
    };
    let fleet = environment(include_str!("../fixtures/environment-fleet/document.json"))?;
    assert_eq!(fleet, want, "decisions [147], [154], [173], [373], [623], and [637]: no `servers`, each thing placed by its row, a binary present on its host when unstated");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::lowest(1)]
#[case::highest(65_535)]
fn instance_major_decodes_as_written(#[case] major: u16) -> Result<(), Failure> {
    let majors = stated(&format!(r#""instances":[{{"part":"postgres","id":"instance:main","major":{major}}}]"#))?.instances.into_iter().map(|instance| instance.major).collect::<Vec<_>>();
    assert_eq!(majors, vec![NonZero::new(major)], "decision [174]: a whole number from 1 to 65535: {major}");
    Ok(())
}

#[rstest]
#[case::bucket("bucket", Part::Bucket)]
#[case::stream("stream", Part::Stream)]
#[case::identity("identity", Part::Identity)]
fn instance_part_decodes_from_its_request_word(#[case] word: &str, #[case] want: Part) -> Result<(), Failure> {
    let parts = stated(&format!(r#""instances":[{{"part":"{word}","id":"instance:main"}}]"#))?.instances.into_iter().map(|instance| instance.part).collect::<Vec<_>>();
    assert_eq!(parts, vec![want], "decisions [173] and [371]: the request builder's word, {word}");
    Ok(())
}

/// Decision 623: `on` is a machine, a list of them, or a vendor's form, and `replicas` a count above zero, each left out where unstated.
#[rstest]
#[case::machine(
    r#"{"thing":"instance:main","on":"machine:web"}"#,
    || Ok(Place { thing: Thing::Instance(Id { name: Name::try_new("main")? }), on: Some(On::Machines(nev![machine("web")?])), replicas: None })
)]
#[case::list_of_one(
    r#"{"thing":"daemon:exporter","on":["machine:web"]}"#,
    || Ok(Place { thing: Thing::Daemon(Id { name: Name::try_new("exporter")? }), on: Some(On::Machines(nev![machine("web")?])), replicas: None })
)]
#[case::form(r#"{"thing":"bucket","on":"cloudflare.r2"}"#, || Ok(Place { thing: Thing::Part(Part::Bucket), on: Some(On::Form(Form::Cloudflare)), replicas: None }))]
#[case::copies_alone(r#"{"thing":{"app":"app:portfolio","process":"web"},"replicas":65535}"#, || Ok(Place { thing: Thing::Process(portfolio("web")?), on: None, replicas: NonZero::new(65_535) }))]
fn place_row_decodes_as_written(#[case] row: &str, #[case] want: fn() -> Result<Place, Refusal>) -> Result<(), Box<dyn core::error::Error>> {
    let held = r#""machines":[@web],"instances":[{"part":"postgres","id":"instance:main"}],"daemons":[{"id":"daemon:exporter","command":["exporter"]}]"#;
    let place = stated(&format!(r#"{held},"place":[{row}]"#))?.place;
    assert_eq!(place, vec![want()?], "decision [623]: {row}");
    Ok(())
}

#[rstest]
#[case::local_and_a_letter("locale")]
#[case::local_after_a_word("nonlocal")]
fn environment_whose_name_holds_local_decodes_as_written(#[case] name: &str) -> Result<(), Box<dyn core::error::Error>> {
    let ids = golden(&document(&format!(r#"[{{"id":"environment:{name}"}}]"#)))?.environments.into_iter().map(|environment| environment.id).collect::<Vec<_>>();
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
#[case::label_of_sixty_three(&format!("{}.example", "a".repeat(63)))]
#[case::second_label_of_sixty_three(&format!("example.{}", "a".repeat(63)))]
#[case::two_hundred_fifty_three_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)))]
fn domain_within_the_rule_is_kept_unchanged(#[case] domain: &str) -> Result<(), Refusal> {
    assert_eq!(Domain::try_new(domain)?.as_ref(), domain, "decision [142]: labels of 1 to 63 characters, 253 in all");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::label_of_sixty_four(&format!("{}.example", "a".repeat(64)))]
#[case::two_hundred_fifty_four_in_all(&format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(62)))]
#[case::label_opening_with_a_hyphen("-shop.example")]
#[case::second_label_opening_with_a_hyphen("shop.-example")]
#[case::label_closing_with_a_hyphen("shop-.example")]
#[case::empty_label("shop..example")]
#[case::trailing_dot("shop.example.")]
#[case::leading_dot(".shop.example")]
fn domain_outside_the_rule_is_refused_as_written(#[case] domain: &str) {
    assert_eq!(Domain::try_new(domain).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain.to_owned() }), "decision [142]: domain {domain:?}");
}

#[rstest]
#[case::address_of_ipv6_written_whole("2001:0db8:0000:0000:0000:0000:0000:0007")]
#[case::host_name_of_four_numbers_no_address_holds("999.7.8.9")]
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
fn host_outside_the_rule_is_refused_as_written(#[case] host: &str) {
    assert_eq!(Host::try_new(host).map(|_| ()), Err(Refusal::Value { rule: Rule::Host, found: host.to_owned() }), "decision [186]: host {host:?}");
}

#[rstest]
#[case::without_slash("shop")]
#[case::empty("")]
#[case::space("/my shop")]
fn route_path_outside_the_rule_is_refused_as_written(#[case] path: &str) {
    assert_eq!(HttpPath::try_new(path).map(|_| ()), Err(Refusal::Value { rule: Rule::Path, found: path.to_owned() }), "decision [176]: `/`, then no whitespace and no control character: {path:?}");
}

// --- [REFUSED]

#[rstest]
#[case::environments_as_a_map(r#"{"production":{}}"#, "environments")]
#[case::environment_without_identity(r#"[{"label":"staging"}]"#, "environments[0]")]
#[case::environment_as_a_list(r#"[["environment:production",null,null,[],null,[],[],null,[],null,[],[],[],[],[]]]"#, "environments[0]")]
#[case::identity_of_another_kind(r#"[{"id":"machine:production"}]"#, "environments[0].id")]
#[case::second_environment_at_its_index(r#"[{"id":"environment:production"},{"id":"environment:staging","label":"Staging"}]"#, "environments[1].label")]
fn refused_environment_is_named_by_its_path(#[case] environments: &str, #[case] path: &str) { assert_refused_at(&document(environments), golden, path, "decisions [141] and [145]"); }

#[rstest]
#[case::field_an_environment_does_not_hold(r#""region":"nyc3""#, "environments[0].region")]
// Decisions 623, 631, and 637: `hosting`, an environment's `on`, and `servers` leave.
#[case::hosting(r#""hosting":"vendor""#, "environments[0].hosting")]
#[case::on_of_the_environment(r#""machines":[@web],"on":"machine:web""#, "environments[0].on")]
#[case::servers(r#""machines":[@web],"servers":["machine:web"]"#, "environments[0].servers")]
#[case::scheduling_as_a_tagged_word(r#""scheduling":{"machine":null}"#, "environments[0].scheduling")]
#[case::machine_by_identity_alone(r#""machines":["machine:web"]"#, "environments[0].machines[0]")]
#[case::empty_apps(r#""apps":[]"#, "environments[0].apps")]
// Decision 625: a label is a name.
#[case::label_outside_the_name_rule(r#""label":"Live""#, "environments[0].label")]
#[case::label_of_two_hyphens(r#""label":"pr--7""#, "environments[0].label")]
fn refused_environment_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(fields)), golden, path, "decisions [147], [156], [167], [373], [623], [625], [631], and [637]");
}

/// Decision 627: a zone is a value of a zone's module, never its identity alone.
#[rstest]
#[case::identity_alone(r#"[{"id":"environment:production","zone":"zone:example.com"}]"#, "environments[0].zone")]
#[case::form_of_no_vendor(r#"[{"id":"environment:production","zone":{"example.zone":{"id":"zone:example.com"}}}]"#, "environments[0].zone")]
#[case::domain_refused(r#"[{"id":"environment:production","zone":{"cloudflare.zone":{"id":"zone:Example.com"}}}]"#, "environments[0].zone.cloudflare.zone.id")]
fn refused_zone_is_named_by_its_path(#[case] environments: &str, #[case] path: &str) { assert_refused_at(&document(environments), golden, path, "decision [627]"); }

#[rstest]
#[case::as_a_list(r#"["machine:web",{"ssh":{"host":"203.0.113.7"}}]"#, "")]
#[case::form_in_place_of_capacity(r#"{"id":"machine:web","form":{"ssh":{"host":"203.0.113.7"}}}"#, ".form")]
#[case::capacity_outside_its_forms(r#"{"id":"machine:web","capacity":{"vps":{"host":"203.0.113.7"}}}"#, ".capacity")]
#[case::capacity_of_no_form(r#"{"id":"machine:web","capacity":{}}"#, ".capacity")]
#[case::capacity_of_two_forms(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7"},"digitalocean.server":{"size":"<plan>"}}}"#, ".capacity")]
#[case::ssh_as_a_bare_word(r#"{"id":"machine:web","capacity":"ssh"}"#, ".capacity.ssh")]
#[case::ssh_as_a_list(r#"{"id":"machine:web","capacity":{"ssh":["203.0.113.7",null]}}"#, ".capacity.ssh")]
#[case::ssh_with_a_port(r#"{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","port":22}}}"#, ".capacity.ssh.port")]
fn refused_machine_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(&format!(r#""machines":[{row}]"#))), golden, &format!("environments[0].machines[0]{path}"), "decisions [148] and [186]");
}

#[rstest]
#[case::as_a_list(r#"["postgres","instance:main",null,null,null]"#, "")]
#[case::part_of_a_member(r#"{"part":"valkey","id":"instance:main"}"#, ".part")]
#[case::part_of_a_queue(r#"{"part":"queue","id":"instance:main"}"#, ".part")]
#[case::part_of_a_called_request(r#"{"part":{"postgres":{}},"id":"instance:main"}"#, ".part")]
#[case::lifetime_of_an_instance(r#"{"part":"postgres","id":"instance:main","lifetime":"ephemeral"}"#, ".lifetime")]
#[case::major_zero(r#"{"part":"postgres","id":"instance:main","major":0}"#, ".major")]
#[case::major_past_the_highest(r#"{"part":"postgres","id":"instance:main","major":65536}"#, ".major")]
#[case::serves_empty(r#"{"part":"postgres","id":"instance:main","serves":[]}"#, ".serves")]
#[case::serves_an_app_without_its_kind(r#"{"part":"postgres","id":"instance:main","serves":["portfolio"]}"#, ".serves[0]")]
#[case::serves_an_object_of_no_key(r#"{"part":"postgres","id":"instance:main","serves":[{}]}"#, ".serves[0]")]
#[case::serves_a_queue_its_app_alone_holds(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"retention":"1d"}}]}"#, ".serves[0]")]
#[case::serves_a_queue_holding_no_name(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{}}]}"#, ".serves[0].queue")]
#[case::serves_a_queue_as_a_list(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":["uploads",null]}]}"#, ".serves[0].queue")]
#[case::serves_a_request_other_than_a_queue(r#"{"part":"postgres","id":"instance:main","serves":[{"postgres":{}}]}"#, ".serves[0]")]
#[case::serves_a_queue_and_a_second_key(r#"{"part":"postgres","id":"instance:main","serves":[{"queue":{"name":"uploads"},"postgres":{}}]}"#, ".serves[0]")]
// Decisions 623, 624, 629, and 638: an instance's `keep` and `on` leave, and its `move` is a word of four.
#[case::keep(r#"{"part":"postgres","id":"instance:main","keep":{}}"#, ".keep")]
#[case::on(r#"{"part":"postgres","id":"instance:main","on":"machine:web"}"#, ".on")]
#[case::move_outside_its_words(r#"{"part":"postgres","id":"instance:main","move":"dump"}"#, ".move")]
fn refused_instance_is_named_by_its_path(#[case] instance: &str, #[case] path: &str) {
    let text = document(&production(&format!(r#""machines":[@web],"instances":[{instance}]"#)));
    assert_refused_at(&text, golden, &format!("environments[0].instances[0]{path}"), "decisions [143], [153], [171], [174], [371], and [373]");
}

#[rstest]
#[case::as_a_list(r#"[{"app":"app:portfolio","process":"work"},"machine:web",null]"#, "")]
#[case::thing_as_a_list(r#"{"thing":["app:portfolio","work"]}"#, ".thing")]
#[case::thing_by_name_in_place_of_process(r#"{"thing":{"app":"app:portfolio","name":"work"}}"#, ".thing.name")]
#[case::thing_a_machine(r#"{"thing":"machine:web"}"#, ".thing")]
#[case::thing_an_app(r#"{"thing":"app:portfolio"}"#, ".thing")]
#[case::thing_a_queue(r#"{"thing":"queue"}"#, ".thing")]
#[case::thing_a_refused_identity(r#"{"thing":"container:Search"}"#, ".thing")]
#[case::process_in_place_of_thing(r#"{"process":{"app":"app:portfolio","process":"work"}}"#, ".process")]
#[case::machine_in_place_of_on(r#"{"thing":"container:search","machine":"machine:web"}"#, ".machine")]
#[case::on_of_no_machine(r#"{"thing":"container:search","on":[]}"#, ".on")]
#[case::on_holding_a_refused_machine(r#"{"thing":"container:search","on":["machine:web","box"]}"#, ".on[1]")]
#[case::on_holding_a_whole_machine(r#"{"thing":"container:search","on":@web}"#, ".on")]
#[case::on_of_no_form(r#"{"thing":"bucket","on":"seaweedfs"}"#, ".on")]
#[case::replicas_zero(r#"{"thing":"container:search","replicas":0}"#, ".replicas")]
fn refused_place_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(&format!(r#""machines":[@web],"place":[{row}]"#))), golden, &format!("environments[0].place[0]{path}"), "decisions [146] and [623]");
}

#[rstest]
#[case::as_a_list(r#"[{"app":"app:portfolio","process":"web"},null,null,null,null]"#, "")]
#[case::zone_by_identity_alone(r#"{"target":{"app":"app:portfolio","process":"web"},"zone":"zone:example.org"}"#, ".zone")]
#[case::zone_with_a_refused_domain(r#"{"target":{"app":"app:portfolio","process":"web"},"zone":{"cloudflare.zone":{"id":"zone:Example.org"}}}"#, ".zone.cloudflare.zone.id")]
#[case::target_an_app(r#"{"target":"app:portfolio"}"#, ".target")]
#[case::target_a_part_other_than_identity(r#"{"target":"postgres"}"#, ".target")]
#[case::target_process_with_a_refused_name(r#"{"target":{"app":"app:portfolio","process":"Web"}}"#, ".target.process")]
#[case::host_in_place_of_subdomain(r#"{"target":{"app":"app:portfolio","process":"web"},"host":"www"}"#, ".host")]
#[case::timeout_of_no_unit(r#"{"target":{"app":"app:portfolio","process":"web"},"timeout":"30"}"#, ".timeout")]
fn refused_route_is_named_by_its_path(#[case] route: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(&format!(r#""routes":[{route}]"#))), golden, &format!("environments[0].routes[0]{path}"), "decisions [151], [176], and [374]");
}

#[rstest]
#[case::as_a_list(r#"["app:portfolio",{"logLevel":"warn"}]"#, "")]
#[case::key_with_an_underscore(r#"{"app":"app:portfolio","values":{"log_level":"warn"}}"#, ".values.log_level")]
#[case::key_repeated(r#"{"app":"app:portfolio","values":{"logLevel":"warn","logLevel":"error"}}"#, ".values")]
#[case::row_with_an_identity(r#"{"id":"set:portfolio","app":"app:portfolio","values":{"logLevel":"warn"}}"#, ".id")]
fn refused_set_row_is_named_by_its_path(#[case] row: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(&format!(r#""settings":[{row}]"#))), golden, &format!("environments[0].settings[0]{path}"), "decisions [146] and [152]");
}

#[rstest]
#[case::container_port_zero(r#""containers":[{"id":"container:search","image":"<image>","port":0}]"#, "environments[0].containers[0].port")]
#[case::container_port_above_the_highest(r#""containers":[{"id":"container:search","image":"<image>","port":65536}]"#, "environments[0].containers[0].port")]
#[case::daemon_with_a_port(r#""daemons":[{"id":"daemon:exporter","command":["exporter"],"port":9100}]"#, "environments[0].daemons[0].port")]
// Decision 623: a container's and a daemon's `on` leave for a place row.
#[case::container_on_a_machine(r#""containers":[{"id":"container:search","image":"<image>","on":"machine:web"}]"#, "environments[0].containers[0].on")]
#[case::daemon_on_a_machine(r#""daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:web"}]"#, "environments[0].daemons[0].on")]
fn refused_container_or_daemon_of_an_environment_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_refused_at(&document(&production(fields)), golden, path, "decisions [154], [196], and [623]");
}

// --- [RULES]

#[rstest]
#[case::environment_twice(r#"[{"id":"environment:production"},{"id":"environment:production"}]"#, Kind::Environment, "production")]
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
fn one_identity_declared_twice_in_its_scope_is_refused_once_by_that_scope(#[case] environments: &str, #[case] kind: Kind, #[case] name: &str, #[case(opt)] scope: Option<&str>) -> Result<(), Refusal> {
    let by = scope.map_or(Ok(Subject::Backend), |scope| thing(Kind::Environment, scope))?;
    let want = Refusal::Duplicate { subject: thing(kind, name)?, by: nebts![by] };
    assert_refusals(&document(environments), checked, &[want], "decisions [141], [143], [144], and [158]: unique in its environment, or in the backend where none is named");
    Ok(())
}

#[rstest]
#[case::container(r#"{"containers":[{"id":"container:search","image":"<image>","on":"machine:web"}]}"#, "local.containers[0].on")]
#[case::daemon(r#"{"daemons":[{"id":"daemon:exporter","command":["exporter"],"on":"machine:web"}]}"#, "local.daemons[0].on")]
fn thing_of_local_placed_on_a_machine_is_refused_at_its_on(#[case] local: &str, #[case] path: &str) {
    assert_refused_at(&backend(Some(ROOT), Some(local), r#"[{"id":"environment:production","machines":[@web]}]"#), golden, path, "decisions [154] and [623]: no `on` in `local`");
}

#[test]
fn app_named_twice_in_apps_is_refused_once() -> Result<(), Refusal> {
    let want = unresolved(in_production()?, thing(Kind::App, "shop")?, Subject::Backend);
    assert_refusals(&document(&production(r#""apps":["app:shop","app:shop"]"#)), checked, &[want], "decision [160]: one relation, refused once");
    Ok(())
}

#[rstest]
// Decisions 147 and 623: a machine a place row names sits in that row's environment.
#[case::process(r#""place":[{"thing":{"app":"app:portfolio","process":"work"},"on":"machine:far"}]"#, Thing::Process(portfolio("work")?))]
#[case::container(
    r#""containers":[{"id":"container:search","image":"<image>"}],"place":[{"thing":"container:search","on":["machine:web","machine:far"]}]"#,
    Thing::Container(Id { name: Name::try_new("search")? })
)]
#[case::daemon(r#""daemons":[{"id":"daemon:exporter","command":["exporter"]}],"place":[{"thing":"daemon:exporter","on":"machine:far"}]"#, Thing::Daemon(Id { name: Name::try_new("exporter")? }))]
#[case::instance(r#""instances":[{"part":"postgres","id":"instance:main"}],"place":[{"thing":"instance:main","on":"machine:far"}]"#, Thing::Instance(Id { name: Name::try_new("main")? }))]
#[case::part(r#""place":[{"thing":"postgres","on":"machine:far"}]"#, Thing::Part(Part::Postgres))]
fn place_row_naming_a_machine_outside_its_environment_is_refused_by_its_row(#[case] fields: &str, #[case] placing: Thing) -> Result<(), Refusal> {
    let want = unresolved(row(placing), thing(Kind::Machine, "far")?, in_production()?);
    assert_refusals(&document(&production(&format!(r#""machines":[@web],{fields}"#))), checked, &[want], "decisions [147] and [623]");
    Ok(())
}

#[test]
fn machine_named_twice_by_one_row_outside_its_environment_is_refused_once() -> Result<(), Refusal> {
    let fields = r#""machines":[@web],"containers":[{"id":"container:search","image":"<image>"}],"place":[{"thing":"container:search","on":["machine:far","machine:far"]}]"#;
    let want = unresolved(row(Thing::Container(Id { name: Name::try_new("search")? })), thing(Kind::Machine, "far")?, in_production()?);
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [623]: one relation, refused once");
    Ok(())
}

#[rstest]
#[case::container(r#"{"thing":"container:search"}"#, Thing::Container(Id { name: Name::try_new("search")? }), thing(Kind::Container, "search"))]
#[case::daemon(r#"{"thing":"daemon:exporter"}"#, Thing::Daemon(Id { name: Name::try_new("exporter")? }), thing(Kind::Daemon, "exporter"))]
#[case::instance(r#"{"thing":"instance:main"}"#, Thing::Instance(Id { name: Name::try_new("main")? }), thing(Kind::Instance, "main"))]
fn place_row_of_a_thing_its_environment_lacks_is_refused_by_its_row(#[case] placed: &str, #[case] placing: Thing, #[case] names: Result<Subject, Refusal>) -> Result<(), Refusal> {
    let want = unresolved(row(placing), names?, in_production()?);
    assert_refusals(&document(&production(&format!(r#""place":[{placed}]"#))), checked, &[want], "decision [623]: a container, a daemon, or an instance of its environment");
    Ok(())
}

#[rstest]
#[case::process_at_a_vendor(r#"{"thing":{"app":"app:portfolio","process":"web"},"on":"cloudflare.r2"}"#, || Ok(Thing::Process(portfolio("web")?)), Form::Cloudflare)]
#[case::container_at_a_vendor(r#"{"thing":"container:search","on":"backblaze.b2"}"#, || Ok(Thing::Container(Id { name: Name::try_new("search")? })), Form::Backblaze)]
#[case::cache_at_object_storage(r#"{"thing":"instance:sessions","on":"cloudflare.r2"}"#, || Ok(Thing::Instance(Id { name: Name::try_new("sessions")? })), Form::Cloudflare)]
#[case::postgres_at_object_storage(r#"{"thing":"postgres","on":"cloudflare.r2"}"#, || Ok(Thing::Part(Part::Postgres)), Form::Cloudflare)]
#[case::bucket_at_the_secret_store(r#"{"thing":"bucket","on":"doppler.project"}"#, || Ok(Thing::Part(Part::Bucket)), Form::Doppler)]
fn place_row_at_a_form_outside_its_things_category_is_refused_by_its_row(#[case] placed: &str, #[case] placing: fn() -> Result<Thing, Refusal>, #[case] form: Form) -> Result<(), Refusal> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>"}}],"instances":[{{"part":"cache","id":"instance:sessions"}}],"place":[{placed}]"#);
    let want = Refusal::Unhonored { subject: row(placing()?), field: Field::On, by: By::Form(form) };
    assert_refusals(&document(&production(&fields)), checked, &[want], "decision [623]: a form outside the thing's category is refused at check");
    Ok(())
}

#[test]
fn thing_placed_by_two_rows_is_refused_once_by_its_environment() -> Result<(), Refusal> {
    let fields = r#""machines":[@web,@box],"place":[{"thing":"postgres","on":"machine:web"},{"thing":"bucket"},{"thing":"postgres","on":"machine:box"}]"#;
    let want = Refusal::Duplicate { subject: row(Thing::Part(Part::Postgres)), by: nebts![in_production()?] };
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [623]: one row states where a thing runs");
    Ok(())
}

#[rstest]
#[case::in_apps(r#""apps":["app:portfolio","app:shop"]"#, Kind::Environment, "production")]
#[case::in_serves(r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio","app:shop"]}]"#, Kind::Instance, "jobs")]
#[case::twice_in_apps(r#""apps":["app:shop","app:portfolio","app:shop"]"#, Kind::Environment, "production")]
#[case::twice_in_serves(r#""instances":[{"part":"postgres","id":"instance:jobs","serves":["app:shop","app:portfolio","app:shop"]}]"#, Kind::Instance, "jobs")]
fn app_the_backend_does_not_declare_is_refused_once_by_what_names_it(#[case] fields: &str, #[case] kind: Kind, #[case] name: &str) -> Result<(), Refusal> {
    let want = unresolved(thing(kind, name)?, thing(Kind::App, "shop")?, Subject::Backend);
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [160]: listed after an app the backend declares");
    Ok(())
}

#[test]
fn set_row_of_an_app_the_backend_does_not_declare_is_refused_by_that_row() -> Result<(), Refusal> {
    let fields = r#""settings":[{"app":"app:shop","values":{"logLevel":"warn"}}]"#;
    let want = unresolved(Subject::from(Row::Set { app: app("shop")? }), thing(Kind::App, "shop")?, Subject::Backend);
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [160]: the app alone, since no key of an undeclared app is known");
    Ok(())
}

#[rstest]
#[case::once(r#"[{"queue":{"name":"thumbs"}}]"#)]
#[case::twice(r#"[{"queue":{"name":"thumbs"}},"app:portfolio",{"queue":{"name":"thumbs"}}]"#)]
fn named_queue_no_app_requests_is_refused_once_by_its_instance(#[case] serves: &str) -> Result<(), Refusal> {
    let fields = format!(r#""instances":[{{"part":"postgres","id":"instance:jobs","serves":{serves}}}]"#);
    let want = unresolved(thing(Kind::Instance, "jobs")?, Subject::Owner(Owner::Backend { name: Name::try_new("thumbs")? }), Subject::Backend);
    assert_refusals(&document(&production(&fields)), checked, &[want], "decision [160]: once however often `serves` names it");
    Ok(())
}

#[test]
fn rows_of_an_app_apps_leaves_out_are_refused_each_by_its_row() -> Result<(), Refusal> {
    let fields = r#""apps":["app:docs"],"instances":[{"part":"postgres","id":"instance:jobs","serves":["app:portfolio"]}],"settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]"#;
    let want = [
        unresolved(thing(Kind::Instance, "jobs")?, thing(Kind::App, "portfolio")?, in_production()?),
        unresolved(Subject::from(Row::Set { app: app("portfolio")? }), thing(Kind::App, "portfolio")?, in_production()?),
    ];
    assert_refusals(&document(&production(fields)), checked, &want, "decision [160]: a `serves` entry and a set row, in any order");
    Ok(())
}

#[test]
fn place_row_of_an_app_the_backend_does_not_declare_is_refused_by_its_fields() -> Result<(), Refusal> {
    let fields = r#""machines":[@web],"place":[{"thing":{"app":"app:shop","process":"work"},"on":"machine:web"}]"#;
    let want = unresolved(row(Thing::Process(process("shop", "work")?)), thing(Kind::App, "shop")?, Subject::Backend);
    assert_refusals(&document(&production(fields)), checked, &[want], "decisions [146], [160], and [623]");
    Ok(())
}

#[rstest]
#[case::process_its_app_does_not_declare("portfolio", "cron")]
#[case::implied_web_of_an_app_of_no_processes("docs", "web")]
fn place_row_of_a_process_its_app_does_not_declare_is_refused_by_its_row(#[case] app_name: &str, #[case] name: &str) -> Result<(), Refusal> {
    let fields = format!(r#""machines":[@web],"place":[{{"thing":{{"app":"app:portfolio","process":"work"}}}},{{"thing":{{"app":"app:{app_name}","process":"{name}"}}}}]"#);
    let want = unresolved(row(Thing::Process(process(app_name, name)?)), Subject::Process(process(app_name, name)?), thing(Kind::App, app_name)?);
    assert_refusals(&document(&production(&fields)), checked, &[want], "decisions [146], [160], [372], and [623]: past a row of a declared process");
    Ok(())
}

#[test]
fn place_row_of_an_app_apps_leaves_out_is_refused_by_its_row() -> Result<(), Refusal> {
    let fields = r#""machines":[@web],"apps":["app:docs"],"place":[{"thing":{"app":"app:portfolio","process":"work"},"on":"machine:web"}]"#;
    let want = unresolved(row(Thing::Process(portfolio("work")?)), thing(Kind::App, "portfolio")?, in_production()?);
    assert_refusals(&document(&production(fields)), checked, &[want], "decisions [160] and [623]");
    Ok(())
}

#[rstest]
#[case::stated(r#"[{"id":"environment:production","routes":[{"target":{"app":"app:portfolio","process":"web"}},{"target":"identity"}]}]"#)]
#[case::past_a_route_of_its_own_zone(r#"[{"id":"environment:production","routes":[{"target":{"app":"app:portfolio","process":"web"},"zone":@org},{"target":"identity"}]}]"#)]
fn routes_of_an_environment_of_no_zone_are_refused_once_by_it(#[case] environments: &str) -> Result<(), Refusal> {
    let want = Refusal::Unhonored { subject: in_production()?, field: Field::Routes, by: By::NoZone };
    assert_refusals(&document(environments), checked, &[want], "decision [627]: a route answers under its environment's zone or its own");
    Ok(())
}

#[rstest]
#[case::process_its_app_does_not_declare("portfolio", "cron")]
#[case::implied_web_of_an_app_of_no_processes("docs", "web")]
fn route_to_a_process_its_app_does_not_declare_is_refused_by_its_address(#[case] app_name: &str, #[case] name: &str) -> Result<(), Refusal> {
    let fields = format!(r#""routes":[{{"target":{{"app":"app:{app_name}","process":"{name}"}}}}]"#);
    let want = unresolved(address("example.com", None, None)?, Subject::Process(process(app_name, name)?), thing(Kind::App, app_name)?);
    assert_refusals(&document(&production(&fields)), checked, &[want], "decisions [161] and [372]");
    Ok(())
}

#[test]
fn route_to_a_process_of_an_app_apps_leaves_out_is_refused_by_its_address() -> Result<(), Refusal> {
    let fields = r#""apps":["app:docs"],"routes":[{"target":{"app":"app:portfolio","process":"web"}}]"#;
    let want = unresolved(address("example.com", None, None)?, thing(Kind::App, "portfolio")?, in_production()?);
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [161]");
    Ok(())
}

#[rstest]
#[case::declared_nowhere(None, r#"[{"id":"environment:production","zone":@com,"routes":[{"target":"container:search"}]}]"#)]
#[case::in_another_environment(
    None,
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":"container:search"}]},
        {"id":"environment:staging","containers":[{"id":"container:search","image":"<image>","port":7700}]}]"#
)]
#[case::in_local_alone(
    Some(r#"{"containers":[{"id":"container:search","image":"<image>","port":7700}]}"#),
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":"container:search"}]}]"#
)]
fn route_to_a_container_its_environment_lacks_is_refused_by_its_address(#[case] local: Option<&str>, #[case] environments: &str) -> Result<(), Refusal> {
    let want = unresolved(address("example.com", None, None)?, thing(Kind::Container, "search")?, in_production()?);
    assert_refusals(&backend(Some(ROOT), local, environments), checked, &[want], "decisions [144], [161], and [177]: a route's container sits in its environment");
    Ok(())
}

#[rstest]
#[case::process_of_no_port(r#"{"target":{"app":"app:portfolio","process":"work"}}"#)]
#[case::container_of_no_port(r#"{"target":"container:search","subdomain":"search","path":"/search"}"#, "search", "/search")]
fn route_to_a_target_of_no_port_is_refused_by_its_address(#[case] route: &str, #[case(opt)] subdomain: Option<&str>, #[case(opt)] path: Option<&str>) -> Result<(), Refusal> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>"}}],"routes":[{route}]"#);
    let want = Refusal::Unhonored { subject: address("example.com", subdomain, path)?, field: Field::Target, by: By::Port };
    assert_refusals(&document(&production(&fields)), checked, &[want], "decisions [161] and [196]");
    Ok(())
}

#[rstest]
#[case::apex_three_times(r#"[{"target":{"app":"app:portfolio","process":"web"}},{"target":"container:search"},{"target":"container:search"}]"#)]
#[case::subdomain_and_path_twice(
    r#"[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www","path":"/shop"},{"target":"container:search","subdomain":"www","path":"/shop"}]"#,
    "www",
    "/shop"
)]
// Decision 625: the directory's host is `auth` unless stated.
#[case::directory_and_a_route_to_auth(r#"[{"target":"identity"},{"target":"container:search","subdomain":"auth"}]"#, "auth")]
// Decision 627: a route's own zone answers its names as its environment's does.
#[case::own_zone_equal_to_its_environments(r#"[{"target":"container:search","zone":@com},{"target":{"app":"app:portfolio","process":"web"}}]"#)]
fn routes_of_one_name_and_path_are_refused_once_by_their_environment(#[case] routes: &str, #[case(opt)] subdomain: Option<&str>, #[case(opt)] path: Option<&str>) -> Result<(), Refusal> {
    let fields = format!(r#""containers":[{{"id":"container:search","image":"<image>","port":7700}}],"routes":{routes}"#);
    let want = Refusal::Duplicate { subject: address("example.com", subdomain, path)?, by: nebts![in_production()?] };
    assert_refusals(&document(&production(&fields)), checked, &[want], "decisions [161], [625], and [627]");
    Ok(())
}

#[rstest]
#[case::subdomain_of_two_environments(
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"www","path":"/shop"}]},
        {"id":"environment:staging","zone":@com,"containers":[{"id":"container:search","image":"<image>","port":7700}],"routes":[{"target":"container:search","subdomain":"www"}]}]"#,
    Some("www"),
    nev!["production", "staging"]
)]
#[case::apex_of_three_environments_past_a_route_of_another_subdomain(
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"shop"},
                                                 {"target":{"app":"app:portfolio","process":"web"},"path":"/docs"}]},
        {"id":"environment:staging","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"path":"/stage"}]},
        {"id":"environment:preview","routes":[{"target":{"app":"app:portfolio","process":"web"},"zone":@com}]}]"#,
    None,
    nev!["production", "staging", "preview"]
)]
// Decision 625: a label's name is a label's own, so a label equal to another environment's subdomain is one name.
#[case::label_equal_to_a_subdomain(
    r#"[{"id":"environment:production","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"staging"}]},
        {"id":"environment:staging","zone":@com,"label":"staging","routes":[{"target":{"app":"app:portfolio","process":"web"}}]}]"#,
    Some("staging"),
    nev!["production", "staging"]
)]
fn one_name_routed_from_several_environments_is_refused_once_by_each(#[case] environments: &str, #[case] subdomain: Option<&str>, #[case] by: NEVec<&str>) -> Result<(), Refusal> {
    let by = by.into_nonempty_iter().map(|name| thing(Kind::Environment, name)).collect::<Result<_, _>>()?;
    let want = Refusal::Duplicate { subject: address("example.com", subdomain, None)?, by };
    assert_refusals(&document(environments), checked, &[want], "decisions [161] and [625]: one DNS record whatever the paths, by zone and name");
    Ok(())
}

/// Decision 625: an environment's label puts its names beside another's under one zone, `<label>`, `<label>-<subdomain>`, and `auth-<label>`.
#[test]
fn labelled_environment_shares_a_zone_and_its_routes_with_another() {
    let routes = r#"[{"target":{"app":"app:portfolio","process":"web"}},{"target":{"app":"app:portfolio","process":"web"},"subdomain":"api"},{"target":"identity"}]"#;
    let environments = format!(r#"[{{"id":"environment:production","zone":@com,"routes":{routes}}},{{"id":"environment:staging","zone":@com,"label":"staging","routes":{routes}}}]"#);
    assert_refusals(&document(&environments), checked, &[], "decision [625]: two environments, one route list");
}

#[test]
fn labelled_name_past_a_label_of_sixty_three_is_refused_as_written() {
    let subdomain = "a".repeat(60);
    let fields = format!(r#""label":"live","routes":[{{"target":{{"app":"app:portfolio","process":"web"}},"subdomain":"{subdomain}"}}]"#);
    let want = Refusal::Value { rule: Rule::Domain, found: format!("live-{subdomain}") };
    assert_refusals(&document(&production(&fields)), checked, &[want], "decision [625]: `<label>-<subdomain>` is one label of 63 characters at most");
}

#[rstest]
#[case::key_its_app_does_not_state(r#"{"app":"app:portfolio","values":{"theme":"dark"}}"#, "portfolio", "theme")]
#[case::key_of_its_needs(r#"{"app":"app:portfolio","values":{"uploads":"inbox"}}"#, "portfolio", "uploads")]
fn set_row_naming_a_key_its_app_does_not_set_is_refused_by_that_row(#[case] row: &str, #[case] name: &str, #[case] key: &str) -> Result<(), Refusal> {
    let owner = Subject::Owner(Owner::App { app: app(name)?, key: Key::try_new(key)? });
    let want = unresolved(Subject::from(Row::Set { app: app(name)? }), owner, thing(Kind::App, name)?);
    assert_refusals(&document(&production(&format!(r#""settings":[{row}]"#))), checked, &[want], "decision [152]: a key the app lacks");
    Ok(())
}

#[test]
fn set_row_naming_a_secret_is_refused_by_that_row() -> Result<(), Refusal> {
    let fields = r#""settings":[{"app":"app:portfolio","values":{"stripeKey":"sk_live"}}]"#;
    let want = Refusal::Unhonored { subject: Subject::from(Row::Set { app: app("portfolio")? }), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret };
    assert_refusals(&document(&production(fields)), checked, &[want], "decision [152]: a `secret()` key, never written in code");
    Ok(())
}

#[rstest]
#[case::twice_the_first_of_no_value(r#"[{"app":"app:portfolio","values":{}},{"app":"app:portfolio","values":{"logLevel":"error"}}]"#)]
fn second_set_row_of_one_app_is_refused_once_by_its_environment(#[case] settings: &str) -> Result<(), Refusal> {
    let want = Refusal::Duplicate { subject: Subject::from(Row::Set { app: app("portfolio")? }), by: nebts![in_production()?] };
    assert_refusals(&document(&production(&format!(r#""settings":{settings}"#))), checked, &[want], "decisions [152] and [373]: one row per app, a row of no value counting");
    Ok(())
}

#[test]
fn environment_with_machines_and_no_network_or_store_is_refused_by_its_identity() -> Result<(), Refusal> {
    let environments = r#"[{"id":"environment:preview"},{"id":"environment:production","machines":[@web]}]"#;
    let want = [Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoNetwork }, Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoStore }];
    assert_refusals(&backend(None, None, environments), checked, &want, "decisions [620] and [621]: a tailnet and an object storage form, past an environment of none, in any order");
    Ok(())
}

#[rstest]
#[case::no_network(r#""forms":["cloudflare.r2"]"#, By::NoNetwork)]
#[case::secret_store_alone(r#""network":"tailscale.tailnet","forms":["doppler.project"]"#, By::NoStore)]
fn environment_with_machines_short_of_one_slot_is_refused_by_it(#[case] root: &str, #[case] by: By) -> Result<(), Refusal> {
    let want = Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by };
    assert_refusals(&backend(Some(root), None, &production(r#""machines":[@web,@box]"#)), checked, &[want], "decisions [620] and [621]");
    Ok(())
}

#[rstest]
#[case::two_object_storage_forms(r#""network":"tailscale.tailnet","forms":["backblaze.b2","cloudflare.r2"]"#)]
#[case::one_secret_store_twice(r#""network":"tailscale.tailnet","forms":["cloudflare.r2","doppler.project","doppler.project"]"#)]
fn backend_forms_two_of_one_category_are_refused_once_by_the_backend(#[case] root: &str) {
    let want = Refusal::Unhonored { subject: Subject::Backend, field: Field::Forms, by: By::Twice };
    assert_refusals(&backend(Some(root), None, "[]"), checked, &[want], "decisions [164] and [620]");
}

#[rstest]
#[case::machines_with_network_and_store(Some(ROOT), r#""machines":[@web]"#)]
#[case::machines_with_store_and_secret_store_at_vendors(Some(r#""network":"tailscale.tailnet","forms":["cloudflare.r2","doppler.project"]"#), r#""machines":[@web]"#)]
#[case::no_machine_and_no_root(None, r#""machines":[]"#)]
#[case::environment_forms_of_their_own(None, r#""forms":["cloudflare.r2","doppler.project"]"#)]
fn environment_whose_backend_holds_what_its_machines_need_is_kept(#[case] root: Option<&str>, #[case] fields: &str) {
    assert_refusals(&backend(root, None, &production(fields)), checked, &[], "decisions [166], [620], and [621]");
}

#[rstest]
#[case::in_local_alone(r#"{"daemons":[{"id":"daemon:net","command":["net"]}]}"#, r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]}]"#)]
#[case::in_another_environment(
    _,
    r#"[{"id":"environment:production","daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]},{"id":"environment:staging","daemons":[{"id":"daemon:net","command":["net"]}]}]"#
)]
fn daemon_after_a_daemon_of_another_environment_is_refused_by_both(#[case(opt)] local: Option<&str>, #[case] environments: &str) -> Result<(), Refusal> {
    let want = unresolved(thing(Kind::Daemon, "sync")?, thing(Kind::Daemon, "net")?, in_production()?);
    assert_refusals(&backend(Some(ROOT), local, environments), checked, &[want], "decision [144]: `after` names a daemon of its own environment");
    Ok(())
}

#[test]
fn daemons_of_an_environment_around_a_ring_of_five_are_refused_each_beside_an_undeclared_one() -> Result<(), Refusal> {
    let fields = r#""daemons":[{"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:vpn"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]},
        {"id":"daemon:c","command":["c"],"after":["daemon:d"]},{"id":"daemon:d","command":["d"],"after":["daemon:e"]},{"id":"daemon:e","command":["e"],"after":["daemon:a"]}]"#;
    let mut want = ["a", "b", "c", "d", "e"].into_iter().map(|name| Name::try_new(name).map(|name| Refusal::Cycle { daemon: Id { name } })).collect::<Result<Vec<_>, _>>()?;
    want.push(unresolved(thing(Kind::Daemon, "a")?, thing(Kind::Daemon, "vpn")?, in_production()?));
    assert_refusals(&document(&production(fields)), checked, &want, "`DESIGN.md` section 08.3, in a named environment, each daemon on the ring and the one it lacks, in any order");
    Ok(())
}

/// Environments that come nearest a rule of decisions 143 to 161 and 620 to 638 and break none, each named for what it holds:
/// - `scopes` and `kinds`: a container, a daemon, and an instance of one name in two environments, the first two in `local` too, which counts as
///   one environment, and a container, a daemon, and an instance of one name in `kinds`, since two kinds can share a name
/// - `web`: a machine and its environment of one name, machines of other names sitting in other environments
/// - `near`: a machine and an instance named `local`, a name refused for an environment alone, an ephemeral container that restarts `never`, and
///   a daemon after a daemon of its own environment
/// - `placed`: a place row of each kind of thing, each naming a machine of its environment, a part at a form of its category, and a row of
///   neither `on` nor `replicas`
/// - `unplaced`: several machines and no place row under a stated `'machine'`, which only the resolver would refuse
/// - `narrowed`: a place row of a process its `apps` holds
/// - `routed`: a process and a container listed after one of no port, each with a port, routes apart in one of name and path, and a route under
///   a zone of its own
/// - `com` and `org`: one subdomain under two zones, and set rows of one app, one in each environment
/// - `staging`: production's routes under a label
#[test]
fn environments_nearest_each_rule_are_kept() {
    let local = r#"{"containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:exporter","command":["exporter"]}]}"#;
    let environments = r#"[
        {"id":"environment:scopes","containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:exporter","command":["exporter"]}],
         "instances":[{"part":"postgres","id":"instance:main"}]},
        {"id":"environment:kinds","containers":[{"id":"container:search","image":"<image>"}],
         "daemons":[{"id":"daemon:search","command":["search"]},{"id":"daemon:exporter","command":["exporter"]}],
         "instances":[{"part":"postgres","id":"instance:search"},{"part":"cache","id":"instance:main"}]},
        {"id":"environment:web","machines":[@web]},
        {"id":"environment:near","machines":[{"id":"machine:local","capacity":{"ssh":{"host":"10.0.0.9"}}}],
         "instances":[{"part":"postgres","id":"instance:local"}],"containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"never"}}],
         "daemons":[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]}]},
        {"id":"environment:placed","machines":[@box,@far],
         "place":[{"thing":{"app":"app:portfolio","process":"work"},"on":["machine:box","machine:far"],"replicas":3},{"thing":"instance:main","on":"machine:far"},
                  {"thing":"container:search","on":"machine:far"},{"thing":"daemon:exporter"},{"thing":"bucket","on":"cloudflare.r2"},{"thing":"identity"}],
         "instances":[{"part":"postgres","id":"instance:main"}],
         "containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:exporter","command":["exporter"]}]},
        {"id":"environment:unplaced","machines":[@one,@two],"scheduling":"machine"},
        {"id":"environment:narrowed","machines":[@three],"apps":["app:portfolio"],"place":[{"thing":{"app":"app:portfolio","process":"work"},"on":"machine:three"}]},
        {"id":"environment:routed","zone":@com,"containers":[{"id":"container:index","image":"<image>"},{"id":"container:search","image":"<image>","port":7700}],"routes":[
            {"target":{"app":"app:portfolio","process":"web"},"zone":@org},
            {"target":"container:search"},
            {"target":{"app":"app:portfolio","process":"web"},"subdomain":"www","path":"/shop"},
            {"target":"container:search","subdomain":"www","path":"/blog"},
            {"target":"container:search","subdomain":"shop","path":"/shop"},
            {"target":"container:search","subdomain":"www","path":"/shop","zone":@org},
            {"target":{"app":"app:portfolio","process":"web"},"path":"/shop"},
            {"target":{"app":"app:portfolio","process":"web"},"subdomain":"www"},
            {"target":"identity"}]},
        {"id":"environment:com","zone":@com,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"api"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"warn"}}]},
        {"id":"environment:org","zone":@org,"routes":[{"target":{"app":"app:portfolio","process":"web"},"subdomain":"api"}],
         "settings":[{"app":"app:portfolio","values":{"logLevel":"debug"}}]},
        {"id":"environment:staging","zone":@com,"label":"staging","routes":[{"target":"container:search"},{"target":"identity"}],
         "containers":[{"id":"container:search","image":"<image>","port":7700}]}
    ]"#;
    assert_refusals(&backend(Some(ROOT), Some(local), environments), checked, &[], "no rule broken");
}

/// Each rule is broken past the first row or key that could break it: a second route names an app the backend does not declare, a second set row
/// holds a secret and a key its app lacks beside a plain setting, and a place row names both a machine outside its environment and a process its app
/// does not declare.
#[test]
fn every_broken_rule_of_every_environment_is_reported_together() -> Result<(), Refusal> {
    let environments = r#"[
        {"id":"environment:production","zone":@com,"machines":[@web],
         "containers":[{"id":"container:search","image":"<image>"},{"id":"container:search","image":"<image>"}],
         "routes":[{"target":{"app":"app:portfolio","process":"work"}},
                   {"subdomain":"api","path":"/docs","target":{"app":"app:shop","process":"web"}}],
         "settings":[{"app":"app:docs","values":{}},{"app":"app:portfolio","values":{"logLevel":"warn","stripeKey":"sk_live","theme":"dark"}}],
         "place":[{"thing":{"app":"app:portfolio","process":"work"},"on":"machine:web"},{"thing":{"app":"app:portfolio","process":"cron"},"on":"machine:far"}]},
        {"id":"environment:staging","machines":[@box],"place":[{"thing":"postgres","on":"machine:far"}],"routes":[{"target":"identity"}]}
    ]"#;
    let (route, set) = (address("example.com", Some("api"), Some("/docs"))?, Subject::from(Row::Set { app: app("portfolio")? }));
    let place = row(Thing::Process(portfolio("cron")?));
    let staging = thing(Kind::Environment, "staging")?;
    let want = [
        Refusal::Duplicate { subject: thing(Kind::Container, "search")?, by: nebts![in_production()?] },
        Refusal::Unhonored { subject: address("example.com", None, None)?, field: Field::Target, by: By::Port },
        unresolved(route, thing(Kind::App, "shop")?, Subject::Backend),
        Refusal::Unhonored { subject: set.clone(), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret },
        unresolved(set, Subject::Owner(Owner::App { app: app("portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?),
        unresolved(place.clone(), thing(Kind::Machine, "far")?, in_production()?),
        unresolved(place, Subject::Process(portfolio("cron")?), thing(Kind::App, "portfolio")?),
        unresolved(row(Thing::Part(Part::Postgres)), thing(Kind::Machine, "far")?, staging.clone()),
        Refusal::Unhonored { subject: staging, field: Field::Routes, by: By::NoZone },
    ];
    assert_refusals(&document(environments), checked, &want, "each rule broken, in each environment, in any order");
    Ok(())
}

#[rstest]
#[case::place_row_outside_its_environment(
    || Ok(unresolved(row(Thing::Process(portfolio("work")?)), thing(Kind::Machine, "far")?, in_production()?)),
    "the place row of process `work` of `app:portfolio` names `machine:far`, which `environment:production` does not hold"
)]
#[case::place_row_of_a_part_at_another_category(
    || Ok(Refusal::Unhonored { subject: row(Thing::Part(Part::Postgres)), field: Field::On, by: By::Form(Form::Cloudflare) }),
    "the place row of `postgres` holds an `on`, which `cloudflare.r2` does not hold"
)]
#[case::route_to_a_process_its_app_lacks(
    || Ok(unresolved(address("example.com", None, None)?, Subject::Process(portfolio("cron")?), thing(Kind::App, "portfolio")?)),
    "the route to `example.com` names process `cron` of `app:portfolio`, which `app:portfolio` does not hold"
)]
#[case::routes_with_no_zone(
    || Ok(Refusal::Unhonored { subject: in_production()?, field: Field::Routes, by: By::NoZone }),
    "`environment:production` holds `routes`, with no `zone` to answer under"
)]
#[case::set_row_of_a_key_its_app_lacks(
    || Ok(unresolved(Subject::from(Row::Set { app: app("portfolio")? }), Subject::Owner(Owner::App { app: app("portfolio")?, key: Key::try_new("theme")? }), thing(Kind::App, "portfolio")?)),
    "the set row of `app:portfolio` names `portfolio.theme`, which `app:portfolio` does not hold"
)]
#[case::machines_with_no_store(
    || Ok(Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoStore }),
    "`environment:production` holds `machines`, with no object storage form in the backend's `forms` to hold its state"
)]
#[case::machines_with_no_network(
    || Ok(Refusal::Unhonored { subject: in_production()?, field: Field::Machines, by: By::NoNetwork }),
    "`environment:production` holds `machines`, with no `network` of the backend to join them"
)]
#[case::route_to_a_target_of_no_port(
    || Ok(Refusal::Unhonored { subject: address("example.com", Some("search"), Some("/search"))?, field: Field::Target, by: By::Port }),
    "the route to `search.example.com/search` holds a `target`, whose process or container states no `port`"
)]
#[case::set_row_of_a_secret(
    || Ok(Refusal::Unhonored { subject: Subject::from(Row::Set { app: app("portfolio")? }), field: Field::Value(Key::try_new("stripeKey")?), by: By::Secret }),
    "the set row of `app:portfolio` holds `stripeKey` in `values`, which `settings` holds as a secret, never written in code nor baked into a build"
)]
#[case::subdomain_routed_from_two_environments(
    || Ok(Refusal::Duplicate { subject: address("example.com", Some("www"), None)?, by: nebts![in_production()?, thing(Kind::Environment, "staging")?] }),
    "the route to `www.example.com` is stated more than once, by `environment:production`, `environment:staging`"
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
    fn every_domain_under_the_rule_is_a_domain_and_a_host_kept_as_written(labels in vec("[a-z0-9]([a-z0-9-]{0,59}[a-z0-9])?", 1..=4)) {
        let domain = labels.join(".");
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(domain.clone()));
        prop_assert_eq!(Host::try_new(domain.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(domain));
    }

    /// Every label holding a character that is no lowercase letter, digit, or hyphen, a control character among them, first or last, makes its domain and its
    /// host refused as written.
    #[test]
    fn every_label_holding_a_mark_outside_the_rule_is_refused_as_a_domain_and_a_host(head in "[a-z0-9]{0,8}", mark in r"[\x00-,/:-@A-Z\[-`{-\x7füé]", tail in "[a-z0-9]{0,8}", first in any::<bool>()) {
        let label = format!("{head}{mark}{tail}");
        let domain = if first { format!("{label}.example") } else { format!("example.{label}") };
        prop_assert_eq!(Domain::try_new(domain.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Domain, found: domain.clone() }));
        prop_assert_eq!(Host::try_new(domain.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Host, found: domain }));
    }
}
