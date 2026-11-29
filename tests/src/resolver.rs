use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEVec, nebts, nev};
use oci_spec::distribution::Reference;
use proptest::option;
use proptest::prelude::{Just, Strategy as _, any, prop_assert_eq, prop_assume, prop_oneof, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_catalog::Member;
use zirbana_document::{Binary, CommandLine, Container, Daemon, Document, DocumentError, Limits, Logs, Program};
use zirbana_resolver::{Instance, Keep, Resources, Share, ShareKind, resolved};
use zirbana_types::{
    Attempts, By, Category, Duration, Field, Id, Key, Kind, Lifetime, Name, Os, Owner, Probe, ProcessReference, Ready, Refusal, Renew, Restart, Scope, Signal, Size, Start, Stop, Subject, Supervisor,
};

use crate::document::{decode, directory, thing};

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

type Resolved = Daemon<Keep, Scope>;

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
            for instance in &mut instances {
                instance.shares.sort();
            }
            instances.sort_by_key(|instance| instance.category);
            Resources { containers, daemons, instances }
        })
        .map_err(|mut refusals| {
            refusals.sort_by_key(ToString::to_string);
            refusals
        })
}

fn resolving(local: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, DocumentError> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{local}}}"#))?;
    Ok(sorted(resolved(&document, system)))
}

fn sync(fields: &str) -> String { format!(r#"{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]}}"#) }

fn stated(start: Option<&str>, restart: Option<Restart>, attempts: Option<Attempts>, ready: Option<&str>, signal: Option<Signal>, seconds: Option<u32>) -> String {
    let stop = [signal.map(|sent| format!(r#""signal":"{sent}""#)), seconds.map(|whole| format!(r#""within":"{whole}s""#))].into_iter().flatten().collect::<Vec<_>>();
    let fields = [
        start.map(|word| format!(r#""start":"{word}""#)),
        restart.map(|policy| format!(r#""restart":"{policy}""#)),
        attempts.map(|limit| match limit {
            Attempts::Unlimited => r#""attempts":"unlimited""#.to_owned(),
            Attempts::Count(count) => format!(r#""attempts":{count}"#),
        }),
        ready.map(|probe| format!(r#""ready":{probe}"#)),
        (!stop.is_empty()).then(|| format!(r#""stop":{{{}}}"#, stop.join(","))),
    ];
    format!(r#","keep":{{{}}}"#, fields.into_iter().flatten().collect::<Vec<_>>().join(","))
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

const fn only(containers: Vec<Container<Keep>>, daemons: Vec<Resolved>) -> Resources { Resources { containers, daemons, instances: Vec::new() } }

fn kept_search() -> Result<Container<Keep>, Refusal> {
    let stop = Stop { signal: None, within: "10s".parse::<Duration>()? };
    let keep = Keep { start: Start::Boot, restart: Restart::Always, attempts: Attempts::Unlimited, ready: None, stop };
    let id = Id::try_from(Name::try_new("search")?)?;
    let image = Reference::with_tag("docker.io".to_owned(), "library/busybox".to_owned(), "1.37.0".to_owned());
    Ok(Container { id, image, command: None, env: BTreeMap::new(), lifetime: Lifetime::Stable, keep, port: None, logs: Logs::default(), on: () })
}

fn kept_sync() -> Result<Resolved, Refusal> {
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
fn bare_document_resolves_with_every_default(#[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let document = decode(include_str!("../fixtures/definitions/local-bare/document.json"))?;
    assert_eq!(sorted(resolved(&document, system)), Ok(only(vec![kept_search()?], vec![kept_sync()?])), "the bare fixture on {system:?}");
    Ok(())
}

#[test]
fn full_document_resolves_on_linux_as_it_states() -> Outcome {
    let document = decode(include_str!("../fixtures/definitions/local-full/document.json"))?;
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
        limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: BTreeSet::from([Id::try_from(Name::try_new("net")?)?]),
        logs: Logs { max_size: Size(const { NonZero::new(100_000_000).unwrap() }), .. },
        keep: Keep { start: Start::Boot, restart: Restart::Always, attempts: five, ready: Some(Ready::Notify), stop },
        on: (),
    };
    let net = Daemon { id: Id::try_from(Name::try_new("net")?)?, command: CommandLine { program: "net".parse::<Program>()?, arguments: Vec::new() }, ..kept_sync()? };
    assert_eq!(sorted(resolved(&document, Os::Linux)), Ok(only(vec![search], vec![net, sync])), "the full fixture under systemd");
    Ok(())
}

// --- [SUPERVISOR]

#[test]
fn daemon_is_kept_by_launchd_on_a_mac_and_by_systemd_on_linux() -> Outcome {
    let local = sync(r#","keep":{"ready":"notify"}"#);
    let refused = Refusal::Unhonored { subject: Box::new(thing(Kind::Daemon, "sync")?), field: Field::Ready, by: By::Supervisor(Supervisor::Launchd), within: Box::new(Subject::Local) };
    assert_eq!(resolving(&local, Os::Macos)?, Err(nev![refused]), "launchd, local: {local}");
    let kept = kept_sync()?;
    let want = Daemon { keep: Keep { ready: Some(Ready::Notify), ..kept.keep }, ..kept };
    assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), vec![want])), "systemd, local: {local}");
    Ok(())
}

// --- [APPS]

#[rstest]
fn apps_alone_resolve_to_no_container_or_daemon_and_one_instance_per_category_they_request(#[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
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
fn processes_of_local_stating_one_port_are_refused_by_it(#[case] api: u16, #[case] more: &str, #[case] holders: [(&str, &str); 2]) -> Outcome {
    let [first, second] = holders.map(|(app, name)| -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id::try_from(Name::try_new(app)?)?, process: Name::try_new(name)? })) });
    let want = nev![Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by: nebts![first?, second?] }];
    assert_eq!(sorted(resolved(&ported(api, more)?, Os::Linux)), Err(want), "api on {api}, portfolio's more: {more}");
    Ok(())
}

#[test]
fn refusals_of_local_and_of_the_requests_and_processes_of_apps_are_reported_at_once() -> Outcome {
    let document = decode(concat!(
        r#"{"schema":"<version>","backend":"tools","local":{"containers":[{"id":"container:search","image":"busybox:1.37.0","keep":{"start":"login"}}]},"#,
        r#""apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"dddddddddddddddddddddddddddddddddddddddddddddddd":{"postgres":{}}},"#,
        r#""processes":{"web":{"port":3000},"api":{"port":3000}}}]}"#
    ))?;
    let owner = Owner::App { app: Id::try_from(Name::try_new("portfolio")?)?, key: Key::try_new("d".repeat(48))? };
    let process = |name: &str| -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id::try_from(Name::try_new("portfolio")?)?, process: Name::try_new(name)? })) };
    let mut want = nev![
        Refusal::Unhonored { subject: Box::new(thing(Kind::Container, "search")?), field: Field::Start, by: By::Supervisor(Supervisor::Docker), within: Box::new(Subject::Local) },
        Refusal::Unhonored { subject: Box::new(Subject::Owner(owner)), field: Field::Name, by: By::Limit(57), within: Box::new(Subject::Local) },
        Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by: nebts![process("api")?, process("web")?] },
    ];
    want.sort_by_key(ToString::to_string);
    assert_eq!(sorted(resolved(&document, Os::Linux)), Err(want), "a refused container beside a database name past its limit and a port twice");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn container_docker_honors_resolves_alike_on_a_mac_and_on_linux_to_its_stated_keep_over_its_lifetime_defaults(
        ((lifetime_text, lifetime, unstated), (start, restart)) in prop_oneof![
            (
                select(vec![
                    ("", Lifetime::Stable, (Start::Boot, Restart::Always)),
                    (r#","lifetime":"stable""#, Lifetime::Stable, (Start::Boot, Restart::Always)),
                    (
                        r#","lifetime":{"expiring":{"time":"2d"}}"#,
                        Lifetime::Expiring { time: Duration::from_secs(const { NonZero::new(172_800).unwrap() }), renew: None },
                        (Start::Boot, Restart::Always),
                    ),
                    (
                        r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#,
                        Lifetime::Expiring { time: Duration::from_secs(const { NonZero::new(172_800).unwrap() }), renew: Some(Renew::Activity) },
                        (Start::Boot, Restart::Always),
                    ),
                ]),
                prop_oneof![
                    (option::of(Just(("boot", Start::Boot))), option::of(Just(Restart::Always))),
                    (Just(Some(("manual", Start::Manual))), option::of(select(&[Restart::Never, Restart::OnFailure, Restart::Always][..]))),
                ],
            ),
            (
                Just((r#","lifetime":"ephemeral""#, Lifetime::Ephemeral, (Start::Manual, Restart::Never))),
                (option::of(Just(("manual", Start::Manual))), option::of(Just(Restart::Never))),
            ),
        ],
        attempts in option::of(prop_oneof![Just(Attempts::Unlimited), any::<NonZero<u32>>().prop_map(Attempts::Count)]),
        ready in option::of(select(vec![
            (r#"{"tcp":7700}"#, Ready::Probe { probe: Probe::Tcp(const { NonZero::new(7700).unwrap() }), .. }),
            (r#"{"exec":["true"]}"#, Ready::Probe { probe: Probe::Exec(nev!["true".to_owned()]), .. }),
        ])),
        signal in option::of(select(&[Signal::Hup, Signal::Int, Signal::Quit, Signal::Kill, Signal::Usr1, Signal::Usr2, Signal::Term, Signal::Winch][..])),
        seconds in option::of(1_u32..=86_400),
    ) {
        let restarted = restart.unwrap_or(unstated.1);
        prop_assume!(restarted == Restart::OnFailure || !matches!(attempts, Some(Attempts::Count(_))));
        let keep_text = stated(start.map(|(word, _)| word), restart, attempts, ready.as_ref().map(|(text, _)| *text), signal, seconds);
        let local = format!(r#"{{"containers":[{{"id":"container:search","image":"busybox:1.37.0"{lifetime_text}{keep_text}}}]}}"#);
        let within = seconds.map_or(Ok(Stop::within()), |whole| NonZero::try_from(whole).map(Duration::from_secs))?;
        let keep = Keep {
            start: start.map_or(unstated.0, |(_, stated_start)| stated_start),
            restart: restarted,
            attempts: attempts.unwrap_or(Attempts::Unlimited),
            ready: ready.map(|(_, probe)| probe),
            stop: Stop { signal, within },
        };
        let want = Container { lifetime, keep, ..kept_search()? };
        for system in [Os::Macos, Os::Linux] {
            prop_assert_eq!(resolving(&local, system)?, Ok(only(vec![want.clone()], Vec::new())), "local: {} on {:?}", local, system);
        }
    }

    #[test]
    fn daemon_naming_no_user_resolves_on_linux_to_its_stated_keep_over_its_scope_defaults(
        ((scope_text, scope, unstated), start) in prop_oneof![
            (
                select(&[("", Scope::User, Start::Login), (r#","scope":"user""#, Scope::User, Start::Login)][..]),
                option::of(select(&[("login", Start::Login), ("manual", Start::Manual)][..])),
            ),
            (Just((r#","scope":"system""#, Scope::System, Start::Boot)), option::of(select(&[("boot", Start::Boot), ("manual", Start::Manual)][..]))),
        ],
        restart in option::of(select(&[Restart::Never, Restart::OnFailure, Restart::Always][..])),
        attempts in option::of(prop_oneof![Just(Attempts::Unlimited), any::<NonZero<u32>>().prop_map(Attempts::Count)]),
        ready in option::of(select(vec![
            (r#""notify""#, Ready::Notify),
            (r#"{"tcp":5432}"#, Ready::Probe { probe: Probe::Tcp(const { NonZero::new(5432).unwrap() }), .. }),
            (r#"{"exec":["true"]}"#, Ready::Probe { probe: Probe::Exec(nev!["true".to_owned()]), .. }),
        ])),
        signal in option::of(select(&[Signal::Hup, Signal::Int, Signal::Quit, Signal::Kill, Signal::Usr1, Signal::Usr2, Signal::Term, Signal::Winch][..])),
        seconds in option::of(1_u32..=86_400),
    ) {
        let keep_text = stated(start.map(|(word, _)| word), restart, attempts, ready.as_ref().map(|(text, _)| *text), signal, seconds);
        let local = sync(&format!("{scope_text}{keep_text}"));
        let within = seconds.map_or(Ok(Stop::within()), |whole| NonZero::try_from(whole).map(Duration::from_secs))?;
        let want = Daemon {
            scope,
            keep: Keep {
                start: start.map_or(unstated, |(_, stated_start)| stated_start),
                restart: restart.unwrap_or(Restart::OnFailure),
                attempts: attempts.unwrap_or(Attempts::Unlimited),
                ready: ready.map(|(_, probe)| probe),
                stop: Stop { signal, within },
            },
            ..kept_sync()?
        };
        prop_assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), vec![want])), "local: {}", local);
    }
}
