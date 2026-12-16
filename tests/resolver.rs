use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEVec, nebts, nev};
use oci_spec::distribution::Reference;
use rstest::rstest;
use zirbana_document::{
    Attempts, Binary, Category, CommandLine, Container, Daemon, Document, DocumentError, Duration, Id, Keep, Key, Lifetime, Limits, Logs, Member, Name, Os, Owner, Probe, ProcessReference, Program,
    Ready, Refusal, Renew, Restart, Scope, Signal, Size, Start, Stop, Subject,
};
use zirbana_plan::{Instance, Resources, Share, ShareKind, resolved};

use crate::document::{decode, directory};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn sorted(outcome: Result<Resources, NEVec<Refusal>>) -> Result<Resources, NEVec<Refusal>> {
    outcome
        .map(|Resources { mut containers, mut daemons, mut instances }| {
            containers.sort_by(|one, other| one.id.cmp(&other.id));
            daemons.sort_by(|one, other| one.id.cmp(&other.id));
            instances.iter_mut().for_each(|instance| instance.shares.sort());
            instances.sort_by_key(|instance| instance.category);
            Resources { containers, daemons, instances }
        })
        .map_err(|mut refusals| {
            refusals.sort_by_key(ToString::to_string);
            refusals
        })
}

fn ported(api: u16, more: &str) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"tools","apps":[
        {{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}},"cache":"cache"}},
            "processes":{{"web":{{"port":3000}},"work":{{}}{more}}}}},
        {{"id":"app:api","source":{{"node":{{"folder":"./apps/api"}}}},"needs":{{"cache":"cache"}},"processes":{{"web":{{"port":{api}}}}}}},
        {{"id":"app:docs","source":{{"node":{{"folder":"./apps/docs"}}}}}}]}}"#
    ))
}

const fn only(containers: Vec<Container<Keep<Start, Restart, NonZero<u16>>>>, daemons: Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>) -> Resources {
    Resources { containers, daemons, instances: Vec::new() }
}

fn kept_search() -> Result<Container<Keep<Start, Restart, NonZero<u16>>>, Refusal> {
    let stop = Stop { signal: None, within: "10s".parse::<Duration>()? };
    let keep = Keep { start: Start::Boot, restart: Restart::Always, attempts: Attempts::Unlimited, ready: None, stop };
    let id = Id::try_from(Name::try_new("search")?)?;
    let image = Reference::with_tag("docker.io".to_owned(), "library/busybox".to_owned(), "1.37.0".to_owned());
    Ok(Container { id, image, command: None, env: BTreeMap::new(), lifetime: Lifetime::Stable, keep, port: None, logs: Logs::default(), on: () })
}

fn kept_sync() -> Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, Refusal> {
    let stop = Stop { signal: None, within: "10s".parse::<Duration>()? };
    Ok(Daemon {
        id: Id::try_from(Name::try_new("sync")?)?,
        command: CommandLine { program: "sync".parse::<Program>()?, arguments: Vec::new() },
        binary: Binary::Present,
        scope: Scope::User,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: Limits { memory: None, cpus: None, files: None },
        after: BTreeSet::new(),
        logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }), .. },
        keep: Keep { start: Start::Login, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, stop },
        on: (),
    })
}

// --- [FIXTURES]

#[rstest]
fn bare_document_resolves_with_every_default(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let document = decode(include_str!("fixtures/definitions/local-bare/document.json"))?;
    assert_eq!(sorted(resolved(&document, system)), Ok(only(vec![kept_search()?], vec![kept_sync()?])), "the bare fixture on {system:?}");
    Ok(())
}

#[test]
fn full_document_resolves_on_linux_as_it_states() -> Result<(), Failure> {
    let document = decode(include_str!("fixtures/definitions/local-full/document.json"))?;
    let search = Container {
        id: Id::try_from(Name::try_new("search")?)?,
        image: Reference::with_tag("docker.io".to_owned(), "library/busybox".to_owned(), "1.37.0".to_owned()),
        command: Some(nev!["search".to_owned(), "--serve".to_owned()]),
        env: BTreeMap::from([("LOG".parse()?, "warn".to_owned())]),
        lifetime: Lifetime::Expiring { time: "2d".parse::<Duration>()?, renew: Some(Renew::Activity) },
        keep: Keep {
            start: Start::Boot,
            restart: Restart::Always,
            attempts: Attempts::Unlimited,
            ready: Some(Ready::Probe { probe: Probe::Tcp(const { NonZero::new(7700).unwrap() }), within: "30s".parse::<Duration>()? }),
            stop: Stop { signal: Some(Signal::Int), within: "1m".parse::<Duration>()? },
        },
        port: None,
        logs: Logs::default(),
        on: (),
    };
    let five = Attempts::Count(const { NonZero::new(5).unwrap() });
    let stop = Stop { signal: Some(Signal::Hup), within: "30s".parse::<Duration>()? };
    let sync = Daemon {
        id: Id::try_from(Name::try_new("sync")?)?,
        command: CommandLine { program: "/opt/sync/sync".parse::<Program>()?, arguments: vec!["--watch".to_owned()] },
        binary: Binary::File("./bin/sync".to_owned()),
        scope: Scope::System,
        env: BTreeMap::from([("LOG".parse()?, "warn".to_owned())]),
        cwd: directory("/srv/sync")?,
        user: Some("sync".parse()?),
        limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), cpus: Some(const { NonZero::new(2).unwrap() }), files: Some(const { NonZero::new(4096).unwrap() }) },
        after: BTreeSet::from([Id::try_from(Name::try_new("net")?)?]),
        logs: Logs { max_size: Size(const { NonZero::new(100_000_000).unwrap() }), .. },
        keep: Keep { start: Start::Boot, restart: Restart::Always, attempts: five, ready: Some(Ready::Notify), stop },
        on: (),
    };
    let net = Daemon { id: Id::try_from(Name::try_new("net")?)?, command: CommandLine { program: "net".parse::<Program>()?, arguments: Vec::new() }, ..kept_sync()? };
    assert_eq!(sorted(resolved(&document, Os::Linux)), Ok(only(vec![search], vec![net, sync])), "the full fixture under systemd");
    Ok(())
}

// --- [APPS]

#[rstest]
fn apps_alone_resolve_to_no_container_or_daemon_and_one_instance_per_category_they_request(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let of = |app: &str, key: &str| -> Result<Owner, Refusal> { Ok(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: Key::try_new(key)? }) };
    let cache = |app: &str, replicas: usize| -> Result<Share, Refusal> { Ok(Share { owner: of(app, "cache")?, kind: ShareKind::Prefix, spelling: format!("{app}_cache"), replicas }) };
    let database = Share { owner: of("portfolio", "db")?, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, .. }, spelling: "portfolio_db".to_owned(), replicas: 2 };
    let instances = vec![
        Instance { category: Category::RelationalDatabase, shares: vec![database], placed: Member::Postgres },
        Instance { category: Category::Cache, shares: vec![cache("api", 1)?, cache("portfolio", 2)?], placed: Member::Valkey },
    ];
    let want = Resources { containers: Vec::new(), daemons: Vec::new(), instances };
    assert_eq!(sorted(resolved(&ported(3001, "")?, system)), Ok(want), "apps on ports 3000 and 3001 and none, beside two caches, on {system:?}");
    Ok(())
}

#[rstest]
#[case::of_two_apps(3000, "", [("api", "web"), ("portfolio", "web")])]
#[case::of_one_app(3001, r#","admin":{"port":3000}"#, [("portfolio", "admin"), ("portfolio", "web")])]
fn processes_of_local_stating_one_port_are_refused_by_it(#[case] api: u16, #[case] more: &str, #[case] holders: [(&str, &str); 2]) -> Result<(), Failure> {
    let [first, second] = holders.map(|(app, name)| -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(name)? })) });
    let want = nev![Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by: nebts![first?, second?] }];
    assert_eq!(sorted(resolved(&ported(api, more)?, Os::Linux)), Err(want), "api on {api}, portfolio's more: {more}");
    Ok(())
}
