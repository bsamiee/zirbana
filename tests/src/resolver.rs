//! The resolver over `local`: each declared container and daemon with every default applied for the operating system of this computer, or every refusal a supervisor forces.
//!
//! Golden documents of this slice sit under `tests/ahead/resolver-local/fixtures`, since they have no definition and every folder of `tests/fixtures` holds one.

use core::convert::identity;
use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use proptest::option;
use proptest::prelude::{Just, Strategy as _, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_resolver::{Resources, System, resolved};
use zirbana_types::{
    Attempts, Binary, Container, Daemon, Document, DocumentError, Duration, ExecProbe, Field, Id, Keep, Kind, Lifetime, Limits, Logs, Name, Ready, Refusal, Renew, Restart, Scope, Signal, Size, Start,
    Stop, Supervisor, TcpProbe, decoded,
};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", ENGINE).as_bytes()) }

/// A document of backend `tools` whose `local` holds these fields, decoded.
fn with_local(fields: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{fields}}}"#).as_bytes()) }

/// `local` holding the one container `search` of image `<image>`, with these fields after its image.
fn search(fields: &str) -> String { format!(r#"{{"containers":[{{"id":"container:search","image":"<image>"{fields}}}]}}"#) }

/// `local` holding the one daemon `sync` of command `sync`, with these fields after its command.
fn sync(fields: &str) -> String { format!(r#"{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]}}"#) }

/// Refusals in one order, by their text, since no line orders them.
fn ordered(refusals: impl IntoIterator<Item = Refusal>) -> Vec<Refusal> {
    let mut refusals = refusals.into_iter().collect::<Vec<_>>();
    refusals.sort_by_cached_key(ToString::to_string);
    refusals
}

/// An outcome in one order, since no line orders resources or refusals: containers and daemons by identity, refusals by their text.
///
/// A daemon's `env` and `cwd` are left out on both sides of every comparison, since no decision states the `PATH` or the folder the resolver gives a daemon.
fn settled(outcome: Result<Resources, NEVec<Refusal>>) -> Result<Resources, Vec<Refusal>> {
    outcome
        .map(|Resources { mut containers, daemons, instances }| {
            let mut daemons = daemons.into_iter().map(|daemon| Daemon { env: BTreeMap::new(), cwd: None, ..daemon }).collect::<Vec<_>>();
            containers.sort_by(|one, other| one.id.cmp(&other.id));
            daemons.sort_by(|one, other| one.id.cmp(&other.id));
            Resources { containers, daemons, instances }
        })
        .map_err(ordered)
}

/// What the resolver gives a document of these `local` fields on a system, settled.
fn resolving(fields: &str, system: System) -> Result<Result<Resources, Vec<Refusal>>, DocumentError> { with_local(fields).map(|document| settled(resolved(&document, system))) }

/// Ten seconds, the time a kept thing that states none is given to stop (DESIGN 08.2[05]).
fn ten_seconds() -> Option<Duration> { Duration::try_from(10.seconds()).ok() }

/// `keep` of a declared container that states none of it: boot, always, unlimited, ready once started, `TERM` within 10 seconds (DESIGN 08.2[01]-[05], 08.2 kept thing [04]).
fn container_keep() -> Keep {
    Keep { start: Some(Start::Boot), restart: Some(Restart::Always), attempts: Some(Attempts::Unlimited), ready: None, stop: Some(Stop { signal: Some(Signal::Term), within: ten_seconds() }) }
}

/// `keep` of a declared daemon on `local` that states none of it: login, on failure, unlimited, ready once started, `TERM` within 10 seconds (DESIGN 08.2[01]-[05], 08.2 kept thing [01]).
fn daemon_keep() -> Keep {
    Keep { start: Some(Start::Login), restart: Some(Restart::OnFailure), attempts: Some(Attempts::Unlimited), ready: None, stop: Some(Stop { signal: Some(Signal::Term), within: ten_seconds() }) }
}

/// The container `search` stating its image alone, resolved: stable (DESIGN [112]) and kept as `container_keep` states.
fn kept_search() -> Result<Container, Refusal> {
    Ok(Container { id: Id { name: Name::try_new("search")? }, image: "<image>".to_owned(), command: None, env: BTreeMap::new(), lifetime: Some(Lifetime::Stable), keep: Some(container_keep()) })
}

/// The daemon `sync` stating its command alone, resolved: its program present on the host (DESIGN 08.3[02]), user scope on `local` (DESIGN 08.3[03]),
/// logs rotated at 50 MB (DESIGN 08.3[09]), and kept as `daemon_keep` states.
fn kept_sync() -> Result<Daemon, Refusal> {
    Ok(Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: nev!["sync".to_owned()],
        binary: Some(Binary::Present),
        scope: Some(Scope::User),
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: None,
        after: Vec::new(),
        logs: Some(Logs { max: Some(Size::try_from(ByteSize::b(50_000_000))?) }),
        keep: Some(daemon_keep()),
    })
}

// --- [GOLDEN]

#[rstest]
fn bare_document_resolves_with_every_default(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let document = golden(include_str!("../ahead/resolver-local/fixtures/local-bare/document.json"))?;
    assert_eq!(settled(resolved(&document, system)), Ok(Resources { containers: vec![kept_search()?], daemons: vec![kept_sync()?], instances: Vec::new() }), "the bare golden document on {system:?}");
    Ok(())
}

#[test]
fn full_document_resolves_on_linux_as_it_states() -> Result<(), Box<dyn core::error::Error>> {
    let document = golden(include_str!("../ahead/resolver-local/fixtures/local-full/document.json"))?;
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: Some(nev!["search".to_owned(), "--serve".to_owned()]),
        env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        lifetime: Some(Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: Some(Renew::Activity) }),
        keep: Some(Keep {
            start: Some(Start::Boot),
            restart: Some(Restart::Always),
            attempts: Some(Attempts::Unlimited),
            ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(7700).unwrap() }, within: Some(Duration::try_from(30.seconds())?) })),
            stop: Some(Stop { signal: Some(Signal::Int), within: Some(Duration::try_from(1.minute())?) }),
        }),
    };
    let sync = Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: nev!["/opt/sync/sync".to_owned(), "--watch".to_owned()],
        binary: Some(Binary::File("./bin/sync".to_owned())),
        scope: Some(Scope::System),
        env: BTreeMap::new(),
        cwd: None,
        user: Some("sync".to_owned()),
        limits: Some(Limits { memory: Some(Size::try_from(ByteSize::b(1024 * 1024 * 1024))?), cpus: NonZero::new(2), files: NonZero::new(4096) }),
        after: vec![Id { name: Name::try_new("net")? }],
        logs: Some(Logs { max: Some(Size::try_from(ByteSize::b(100_000_000))?) }),
        keep: Some(Keep {
            start: Some(Start::Boot),
            restart: Some(Restart::Always),
            attempts: Some(Attempts::Count(const { NonZero::new(5).unwrap() })),
            ready: Some(Ready::Notify),
            stop: Some(Stop { signal: Some(Signal::Hup), within: Some(Duration::try_from(30.seconds())?) }),
        }),
    };
    let net = Daemon { id: Id { name: Name::try_new("net")? }, command: nev!["net".to_owned()], ..kept_sync()? };
    assert_eq!(settled(resolved(&document, System::Linux)), Ok(Resources { containers: vec![search], daemons: vec![net, sync], instances: Vec::new() }), "the full golden document under systemd");
    Ok(())
}

#[test]
fn full_document_on_a_mac_is_refused_for_each_daemon_field_launchd_cannot_honor() -> Result<(), Box<dyn core::error::Error>> {
    let document = golden(include_str!("../ahead/resolver-local/fixtures/local-full/document.json"))?;
    let (name, supervisor) = (Name::try_new("sync")?, Supervisor::Launchd);
    let want = [Field::Attempts, Field::Ready, Field::Signal, Field::Memory, Field::Cpus, Field::After].map(|field| Refusal::Unhonored { kind: Kind::Daemon, name: name.clone(), field, supervisor });
    assert_eq!(settled(resolved(&document, System::Mac)), Err(ordered(want)), "the full golden document under launchd, each refusal at once");
    Ok(())
}

// --- [EMPTY]

#[rstest]
#[case::no_local(r#"{"schema":"<version>","backend":"tools"}"#)]
#[case::local_of_no_field(r#"{"schema":"<version>","backend":"tools","local":{}}"#)]
#[case::empty_lists(r#"{"schema":"<version>","backend":"tools","local":{"containers":[],"daemons":[]}}"#)]
#[case::docker_alone(r#"{"schema":"<version>","backend":"tools","local":{"docker":{"start":"login"}}}"#)]
fn document_declaring_no_container_or_daemon_resolves_to_none(#[case] document: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(settled(resolved(&golden(document)?, system)), Ok(Resources { containers: Vec::new(), daemons: Vec::new(), instances: Vec::new() }), "document: {document} on {system:?}");
    Ok(())
}

// --- [CONTAINERS]

#[rstest]
#[case::keep_left_out("", container_keep())]
#[case::keep_of_no_field(r#","keep":{}"#, container_keep())]
#[case::stable_stated(r#","lifetime":"stable""#, container_keep())]
#[case::boot_and_always_stated(r#","keep":{"start":"boot","restart":"always"}"#, container_keep())]
#[case::manual_start_stated(r#","keep":{"start":"manual"}"#, Keep { start: Some(Start::Manual), ..container_keep() })]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#, container_keep())]
#[case::ready_on_a_port(r#","keep":{"ready":{"tcp":7700}}"#, Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(7700).unwrap() }, within: None })), ..container_keep() })]
#[case::ready_on_a_command_within_a_time(
    r#","keep":{"ready":{"exec":["true"],"within":"30s"}}"#,
    Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within: Duration::try_from(30.seconds()).ok() })), ..container_keep() }
)]
#[case::stop_signal_alone(r#","keep":{"stop":{"signal":"INT"}}"#, Keep { stop: Some(Stop { signal: Some(Signal::Int), within: ten_seconds() }), ..container_keep() })]
#[case::stop_time_alone(r#","keep":{"stop":{"within":"30s"}}"#, Keep { stop: Some(Stop { signal: Some(Signal::Term), within: Duration::try_from(30.seconds()).ok() }), ..container_keep() })]
#[case::stop_of_no_field(r#","keep":{"stop":{}}"#, container_keep())]
fn container_resolves_each_keep_field_it_leaves_out_to_its_default(
    #[case] fields: &str,
    #[case] keep: Keep,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let local = search(fields);
    assert_eq!(
        resolving(&local, system)?,
        Ok(Resources { containers: vec![Container { keep: Some(keep), ..kept_search()? }], daemons: Vec::new(), instances: Vec::new() }),
        "local: {local} on {system:?}"
    );
    Ok(())
}

#[rstest]
fn expiring_container_keeps_its_lifetime_and_restarts_always(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let local = search(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#);
    let want = Container { lifetime: Some(Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: Some(Renew::Activity) }), ..kept_search()? };
    assert_eq!(resolving(&local, system)?, Ok(Resources { containers: vec![want], daemons: Vec::new(), instances: Vec::new() }), "local: {local} on {system:?}");
    Ok(())
}

/// An ephemeral container takes the sandbox's row of DESIGN 08.2: it starts by a stated act alone and never restarts (DESIGN [112]).
#[rstest]
#[case::lifetime_alone(r#","lifetime":"ephemeral""#)]
#[case::never_stated(r#","lifetime":"ephemeral","keep":{"restart":"never"}"#)]
#[case::manual_stated(r#","lifetime":"ephemeral","keep":{"start":"manual"}"#)]
fn ephemeral_container_starts_by_a_stated_act_alone_and_never_restarts(#[case] fields: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let local = search(fields);
    let want = Container { lifetime: Some(Lifetime::Ephemeral), keep: Some(Keep { start: Some(Start::Manual), restart: Some(Restart::Never), ..container_keep() }), ..kept_search()? };
    assert_eq!(resolving(&local, system)?, Ok(Resources { containers: vec![want], daemons: Vec::new(), instances: Vec::new() }), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
fn every_signal_stops_a_container_on_either_system(
    #[values(
        ("HUP", Signal::Hup),
        ("INT", Signal::Int),
        ("QUIT", Signal::Quit),
        ("KILL", Signal::Kill),
        ("USR1", Signal::Usr1),
        ("USR2", Signal::Usr2),
        ("TERM", Signal::Term),
        ("WINCH", Signal::Winch)
    )]
    signal: (&str, Signal),
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let (word, stated) = signal;
    let local = search(&format!(r#","keep":{{"stop":{{"signal":"{word}"}}}}"#));
    let want = Container { keep: Some(Keep { stop: Some(Stop { signal: Some(stated), within: ten_seconds() }), ..container_keep() }), ..kept_search()? };
    assert_eq!(resolving(&local, system)?, Ok(Resources { containers: vec![want], daemons: Vec::new(), instances: Vec::new() }), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
#[case::login(r#","keep":{"start":"login"}"#, vec![Field::Start])]
#[case::login_with_a_count_under_always_by_default(r#","keep":{"start":"login","attempts":3}"#, vec![Field::Start, Field::Attempts])]
#[case::never_with_start_left_out(r#","keep":{"restart":"never"}"#, vec![Field::Start])]
#[case::on_failure_with_start_left_out(r#","keep":{"restart":"on-failure"}"#, vec![Field::Start])]
#[case::on_failure_with_boot_stated(r#","keep":{"start":"boot","restart":"on-failure"}"#, vec![Field::Start])]
#[case::ephemeral_with_login_stated(r#","lifetime":"ephemeral","keep":{"start":"login"}"#, vec![Field::Start])]
#[case::ephemeral_with_boot_stated(r#","lifetime":"ephemeral","keep":{"start":"boot"}"#, vec![Field::Start])]
#[case::ephemeral_with_boot_and_never_stated(r#","lifetime":"ephemeral","keep":{"start":"boot","restart":"never"}"#, vec![Field::Start])]
#[case::count_with_restart_left_out(r#","keep":{"attempts":3}"#, vec![Field::Attempts])]
#[case::count_of_one_with_always_stated(r#","keep":{"restart":"always","attempts":1}"#, vec![Field::Attempts])]
#[case::count_with_on_failure(r#","keep":{"restart":"on-failure","attempts":3}"#, vec![Field::Start])]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, vec![Field::Ready])]
fn container_keep_docker_cannot_honor_is_refused_on_either_system(
    #[case] fields: &str,
    #[case] faults: Vec<Field>,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let local = search(fields);
    let search = Name::try_new("search")?;
    let want = ordered(faults.into_iter().map(|field| Refusal::Unhonored { kind: Kind::Container, name: search.clone(), field, supervisor: Supervisor::Docker }));
    assert_eq!(resolving(&local, system)?, Err(want), "local: {local} on {system:?}");
    Ok(())
}

// --- [DAEMONS]

#[rstest]
#[case::keep_left_out("", identity)]
#[case::keep_of_no_field(r#","keep":{}"#, identity)]
#[case::user_scope_stated(r#","scope":"user""#, identity)]
#[case::system_scope_stated(r#","scope":"system""#, |kept| Daemon { scope: Some(Scope::System), ..kept })]
#[case::login_stated(r#","keep":{"start":"login"}"#, identity)]
#[case::manual_start(r#","keep":{"start":"manual"}"#, |kept| Daemon { keep: Some(Keep { start: Some(Start::Manual), ..daemon_keep() }), ..kept })]
#[case::boot_under_system_scope(r#","scope":"system","keep":{"start":"boot"}"#, |kept| Daemon { scope: Some(Scope::System), keep: Some(Keep { start: Some(Start::Boot), ..daemon_keep() }), ..kept })]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, |kept| Daemon { keep: Some(Keep { restart: Some(Restart::Never), ..daemon_keep() }), ..kept })]
#[case::always_restarts(r#","keep":{"restart":"always"}"#, |kept| Daemon { keep: Some(Keep { restart: Some(Restart::Always), ..daemon_keep() }), ..kept })]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#, identity)]
#[case::ready_on_a_port(
    r#","keep":{"ready":{"tcp":9100}}"#,
    |kept| Daemon { keep: Some(Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(9100).unwrap() }, within: None })), ..daemon_keep() }), ..kept }
)]
#[case::ready_on_a_command(
    r#","keep":{"ready":{"exec":["sync","--check"]}}"#,
    |kept| Daemon { keep: Some(Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["sync".to_owned(), "--check".to_owned()], within: None })), ..daemon_keep() }), ..kept }
)]
#[case::term_stated(r#","keep":{"stop":{"signal":"TERM"}}"#, identity)]
#[case::stop_time_alone(
    r#","keep":{"stop":{"within":"30s"}}"#,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Term), within: Duration::try_from(30.seconds()).ok() }), ..daemon_keep() }), ..kept }
)]
#[case::open_files_limit_alone(r#","limits":{"files":4096}"#, |kept| Daemon { limits: Some(Limits { memory: None, cpus: None, files: NonZero::new(4096) }), ..kept })]
#[case::user_under_system_scope(r#","scope":"system","user":"backup""#, |kept| Daemon { scope: Some(Scope::System), user: Some("backup".to_owned()), ..kept })]
#[case::binary_uploaded(r#","binary":{"file":"./bin/sync"}"#, |kept| Daemon { binary: Some(Binary::File("./bin/sync".to_owned())), ..kept })]
#[case::logs_of_no_field(r#","logs":{}"#, identity)]
#[case::logs_at_a_stated_size(r#","logs":{"max":"1GiB"}"#, |kept| Daemon { logs: Some(Logs { max: Size::try_from(ByteSize::b(1024 * 1024 * 1024)).ok() }), ..kept })]
fn daemon_resolves_each_field_it_leaves_out_to_its_default_on_either_system(
    #[case] fields: &str,
    #[case] stated: fn(Daemon) -> Daemon,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let local = sync(fields);
    assert_eq!(resolving(&local, system)?, Ok(Resources { containers: Vec::new(), daemons: vec![stated(kept_sync()?)], instances: Vec::new() }), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
#[case::boot_under_user_scope_left_out(r#","keep":{"start":"boot"}"#, Field::Start, |kept| Daemon { keep: Some(Keep { start: Some(Start::Boot), ..daemon_keep() }), ..kept })]
#[case::boot_under_user_scope_stated(r#","scope":"user","keep":{"start":"boot"}"#, Field::Start, |kept| Daemon { keep: Some(Keep { start: Some(Start::Boot), ..daemon_keep() }), ..kept })]
#[case::count_of_attempts(
    r#","keep":{"attempts":3}"#,
    Field::Attempts,
    |kept| Daemon { keep: Some(Keep { attempts: Some(Attempts::Count(const { NonZero::new(3).unwrap() })), ..daemon_keep() }), ..kept }
)]
#[case::count_of_one_attempt(
    r#","keep":{"attempts":1}"#,
    Field::Attempts,
    |kept| Daemon { keep: Some(Keep { attempts: Some(Attempts::Count(NonZero::<u32>::MIN)), ..daemon_keep() }), ..kept }
)]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, Field::Ready, |kept| Daemon { keep: Some(Keep { ready: Some(Ready::Notify), ..daemon_keep() }), ..kept })]
#[case::hangup(
    r#","keep":{"stop":{"signal":"HUP"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Hup), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::interrupt(
    r#","keep":{"stop":{"signal":"INT"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Int), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::quit(
    r#","keep":{"stop":{"signal":"QUIT"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Quit), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::kill(
    r#","keep":{"stop":{"signal":"KILL"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Kill), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::first_user_signal(
    r#","keep":{"stop":{"signal":"USR1"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Usr1), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::second_user_signal(
    r#","keep":{"stop":{"signal":"USR2"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Usr2), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::window_change(
    r#","keep":{"stop":{"signal":"WINCH"}}"#,
    Field::Signal,
    |kept| Daemon { keep: Some(Keep { stop: Some(Stop { signal: Some(Signal::Winch), within: ten_seconds() }), ..daemon_keep() }), ..kept }
)]
#[case::memory_limit(
    r#","limits":{"memory":"1GiB"}"#,
    Field::Memory,
    |kept| Daemon { limits: Some(Limits { memory: Size::try_from(ByteSize::b(1024 * 1024 * 1024)).ok(), cpus: None, files: None }), ..kept }
)]
#[case::processor_limit(r#","limits":{"cpus":2}"#, Field::Cpus, |kept| Daemon { limits: Some(Limits { memory: None, cpus: NonZero::new(2), files: None }), ..kept })]
fn daemon_field_launchd_cannot_honor_is_refused_on_a_mac_and_kept_on_linux(
    #[case] fields: &str,
    #[case] field: Field,
    #[case] stated: fn(Daemon) -> Daemon,
) -> Result<(), Box<dyn core::error::Error>> {
    let local = sync(fields);
    let sync = Name::try_new("sync")?;
    assert_eq!(resolving(&local, System::Mac)?, Err(vec![Refusal::Unhonored { kind: Kind::Daemon, name: sync, field, supervisor: Supervisor::Launchd }]), "launchd, local: {local}");
    assert_eq!(resolving(&local, System::Linux)?, Ok(Resources { containers: Vec::new(), daemons: vec![stated(kept_sync()?)], instances: Vec::new() }), "systemd, local: {local}");
    Ok(())
}

#[test]
fn daemon_after_another_is_refused_on_a_mac_and_kept_on_linux() -> Result<(), Box<dyn core::error::Error>> {
    let local = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net"]},{"id":"daemon:net","command":["net"]}]}"#;
    let (sync, net) = (Name::try_new("sync")?, Id { name: Name::try_new("net")? });
    assert_eq!(resolving(local, System::Mac)?, Err(vec![Refusal::Unhonored { kind: Kind::Daemon, name: sync, field: Field::After, supervisor: Supervisor::Launchd }]), "launchd, local: {local}");
    let want = vec![Daemon { id: net.clone(), command: nev!["net".to_owned()], ..kept_sync()? }, Daemon { after: vec![net], ..kept_sync()? }];
    assert_eq!(resolving(local, System::Linux)?, Ok(Resources { containers: Vec::new(), daemons: want, instances: Vec::new() }), "systemd, local: {local}");
    Ok(())
}

#[rstest]
#[case::user_on_a_mac(System::Mac, r#","user":"backup""#, vec![(Field::User, Supervisor::Launchd)])]
#[case::user_on_linux(System::Linux, r#","user":"backup""#, vec![(Field::User, Supervisor::Systemd)])]
#[case::boot_and_user_on_a_mac(System::Mac, r#","user":"backup","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Launchd), (Field::User, Supervisor::Launchd)])]
#[case::boot_and_user_on_linux(System::Linux, r#","user":"backup","keep":{"start":"boot"}"#, vec![(Field::User, Supervisor::Systemd)])]
#[case::memory_and_processors_beside_open_files_on_a_mac(
    System::Mac,
    r#","limits":{"memory":"1GiB","cpus":2,"files":4096}"#,
    vec![(Field::Memory, Supervisor::Launchd), (Field::Cpus, Supervisor::Launchd)]
)]
#[case::count_notice_and_interrupt_on_a_mac(
    System::Mac,
    r#","keep":{"attempts":3,"ready":"notify","stop":{"signal":"INT"}}"#,
    vec![(Field::Attempts, Supervisor::Launchd), (Field::Ready, Supervisor::Launchd), (Field::Signal, Supervisor::Launchd)]
)]
fn every_daemon_field_its_supervisor_cannot_honor_is_refused_together(
    #[case] system: System,
    #[case] fields: &str,
    #[case] faults: Vec<(Field, Supervisor)>,
) -> Result<(), Box<dyn core::error::Error>> {
    let local = sync(fields);
    let sync = Name::try_new("sync")?;
    let want = ordered(faults.into_iter().map(|(field, supervisor)| Refusal::Unhonored { kind: Kind::Daemon, name: sync.clone(), field, supervisor }));
    assert_eq!(resolving(&local, system)?, Err(want), "local: {local} on {system:?}");
    Ok(())
}

// --- [TOGETHER]

#[rstest]
#[case::on_a_mac(System::Mac, Supervisor::Launchd, vec![Field::Start, Field::Attempts])]
#[case::on_linux(System::Linux, Supervisor::Systemd, Vec::new())]
fn every_refusal_of_every_container_and_daemon_is_reported_at_once(#[case] system: System, #[case] supervisor: Supervisor, #[case] sync_faults: Vec<Field>) -> Result<(), Box<dyn core::error::Error>> {
    let local = r#"{
        "containers":[{"id":"container:cache","image":"<image>"},{"id":"container:search","image":"<image>","keep":{"start":"login","ready":"notify"}}],
        "daemons":[{"id":"daemon:net","command":["net"],"user":"backup"},{"id":"daemon:sync","command":["sync"],"keep":{"start":"boot","attempts":3}}]
    }"#;
    let (search, net, sync) = (Name::try_new("search")?, Name::try_new("net")?, Name::try_new("sync")?);
    let want = [Field::Start, Field::Ready]
        .map(|field| Refusal::Unhonored { kind: Kind::Container, name: search.clone(), field, supervisor: Supervisor::Docker })
        .into_iter()
        .chain([Refusal::Unhonored { kind: Kind::Daemon, name: net, field: Field::User, supervisor }])
        .chain(sync_faults.into_iter().map(|field| Refusal::Unhonored { kind: Kind::Daemon, name: sync.clone(), field, supervisor }));
    assert_eq!(resolving(local, system)?, Err(ordered(want)), "local: {local} on {system:?}");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// On Linux every daemon that names no user resolves, with its scope and each `keep` field it states as stated, and each one it leaves out at its default.
    #[test]
    fn every_daemon_naming_no_user_resolves_on_linux_as_it_states(
        scope in option::of(select(vec![("user", Scope::User), ("system", Scope::System)])),
        start in option::of(select(vec![("boot", Start::Boot), ("login", Start::Login), ("manual", Start::Manual)])),
        restart in option::of(select(vec![("never", Restart::Never), ("on-failure", Restart::OnFailure), ("always", Restart::Always)])),
        attempts in option::of(prop_oneof![Just(Attempts::Unlimited), (1_u32..).prop_filter_map("a count above zero", NonZero::new).prop_map(Attempts::Count)]),
        ready in option::of(select(vec![
            (r#""notify""#, Ready::Notify),
            (r#"{"tcp":5432}"#, Ready::Tcp(TcpProbe { tcp: const { NonZero::new(5432).unwrap() }, within: None })),
            (r#"{"exec":["true"]}"#, Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within: None })),
        ])),
        signal in option::of(select(vec![
            ("HUP", Signal::Hup), ("INT", Signal::Int), ("QUIT", Signal::Quit), ("KILL", Signal::Kill),
            ("USR1", Signal::Usr1), ("USR2", Signal::Usr2), ("TERM", Signal::Term), ("WINCH", Signal::Winch),
        ])),
        seconds in option::of(1_i64..=86_400),
    ) {
        let stop = [signal.map(|(word, _)| format!(r#""signal":"{word}""#)), seconds.map(|seconds| format!(r#""within":"{seconds}s""#))].into_iter().flatten().collect::<Vec<_>>();
        let keep = [
            start.map(|(word, _)| format!(r#""start":"{word}""#)),
            restart.map(|(word, _)| format!(r#""restart":"{word}""#)),
            attempts.map(|attempts| match attempts {
                Attempts::Unlimited => r#""attempts":"unlimited""#.to_owned(),
                Attempts::Count(count) => format!(r#""attempts":{count}"#),
            }),
            ready.as_ref().map(|(text, _)| format!(r#""ready":{text}"#)),
            (!stop.is_empty()).then(|| format!(r#""stop":{{{}}}"#, stop.join(","))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(",");
        let local = sync(&format!(r#"{},"keep":{{{keep}}}"#, scope.map_or_else(String::new, |(word, _)| format!(r#","scope":"{word}""#))));
        let want = Daemon {
            scope: Some(scope.map_or(Scope::User, |(_, scope)| scope)),
            keep: Some(Keep {
                start: Some(start.map_or(Start::Login, |(_, start)| start)),
                restart: Some(restart.map_or(Restart::OnFailure, |(_, restart)| restart)),
                attempts: Some(attempts.unwrap_or(Attempts::Unlimited)),
                ready: ready.map(|(_, ready)| ready),
                stop: Some(Stop { signal: Some(signal.map_or(Signal::Term, |(_, signal)| signal)), within: Some(Duration::try_from(seconds.unwrap_or(10).seconds())?) }),
            }),
            ..kept_sync()?
        };
        prop_assert_eq!(resolving(&local, System::Linux)?, Ok(Resources { containers: Vec::new(), daemons: vec![want], instances: Vec::new() }), "local: {}", local);
    }

    /// A document of containers alone resolves alike on a Mac and on Linux, since Docker keeps a container on both.
    #[test]
    fn every_container_resolves_alike_on_a_mac_and_on_linux(
        (lifetime, restart) in prop_oneof![
            (
                select(vec!["", r#","lifetime":"stable""#, r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#]),
                select(vec!["", r#""restart":"never","#, r#""restart":"on-failure","#, r#""restart":"always","#]),
            ),
            (Just(r#","lifetime":"ephemeral""#), select(vec!["", r#""restart":"never","#])),
        ],
        start in select(vec!["", r#""start":"boot","#, r#""start":"login","#, r#""start":"manual","#]),
        attempts in select(vec!["", r#""attempts":"unlimited","#, r#""attempts":1,"#, r#""attempts":3,"#]),
        ready in select(vec!["", r#""ready":"notify","#, r#""ready":{"tcp":7700},"#, r#""ready":{"exec":["true"]},"#]),
        signal in select(vec!["HUP", "INT", "QUIT", "KILL", "USR1", "USR2", "TERM", "WINCH"]),
    ) {
        let local = search(&format!(r#"{lifetime},"keep":{{{start}{restart}{attempts}{ready}"stop":{{"signal":"{signal}"}}}}"#));
        let document = with_local(&local)?;
        prop_assert_eq!(settled(resolved(&document, System::Mac)), settled(resolved(&document, System::Linux)), "local: {}", local);
    }
}
