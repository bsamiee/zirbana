//! The resolver over `local`: each declared container and daemon with every default applied for the operating system of this computer,
//! or every refusal a supervisor forces.

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nebts, nev};
use proptest::option;
use proptest::prelude::{Just, Strategy as _, any, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_document::{Binary, CommandLine, Container, Daemon, Document, DocumentError, Limits, Logs, Program, Scope};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{
    Attempts, By, Duration, ExecProbe, Field, HttpProbe, Id, Key, Kind, Lifetime, Name, Os, Owner, ProcessReference, Ready, Refusal, Renew, Restart, Signal, Size, Start, Stop, Subject, Supervisor,
    TcpProbe,
};

use crate::document::{golden, thing};

/// A document of backend `tools` whose `local` holds these fields, decoded.
fn with_local(fields: &str) -> Result<Document, DocumentError> { golden(&format!(r#"{{"schema":"<version>","backend":"tools","local":{fields}}}"#)) }

/// `local` holding the one container `search` of image `<image>`, with these fields after its image.
fn search(fields: &str) -> String { format!(r#"{{"containers":[{{"id":"container:search","image":"<image>"{fields}}}]}}"#) }

/// `local` holding the one daemon `sync` of command `sync`, with these fields after its command.
fn sync(fields: &str) -> String { format!(r#"{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]}}"#) }

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("a case that expects refusals names none")]
    Unrefused,
}

/// What a test returns: nothing, or the first fault of its own arrangement.
type Outcome = Result<(), Failure>;

/// Refusals in one order, by their text, since no line orders them.
fn ordered(refusals: impl IntoIterator<Item = Refusal>) -> Result<NEVec<Refusal>, Failure> {
    let mut refusals = NEVec::try_from_vec(refusals.into_iter().collect()).ok_or(Failure::Unrefused)?;
    refusals.sort_by_key(ToString::to_string);
    Ok(refusals)
}

/// An outcome in one order, since no line orders resources or refusals: containers and daemons by identity, refusals by their text.
fn sorted(outcome: Result<Resources, NEVec<Refusal>>) -> Result<Resources, NEVec<Refusal>> {
    outcome
        .map(|Resources { mut containers, mut daemons, instances }| {
            containers.sort_by(|one, other| one.id.cmp(&other.id));
            daemons.sort_by(|one, other| one.id.cmp(&other.id));
            Resources { containers, daemons, instances }
        })
        .map_err(|mut refusals| {
            refusals.sort_by_key(ToString::to_string);
            refusals
        })
}

/// What the resolver gives a document of these `local` fields on a system, settled.
fn resolving(fields: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, DocumentError> {
    let document = with_local(fields)?;
    Ok(sorted(resolved(&document, system)))
}

/// A daemon as the resolver gives it, its `keep` resolved.
type Resolved = Daemon<Keep, Scope>;

/// Resources of these containers and daemons alone.
const fn only(containers: Vec<Container<Keep>>, daemons: Vec<Resolved>) -> Resources { Resources { containers, daemons, instances: Vec::new() } }

/// The container `search` stating its image alone, resolved: stable (decision 112), and kept at boot, always, unlimited, ready once started,
/// and stopped by its image's own signal within 10 seconds (DESIGN 08.2 rows 01 to 05, 08.2 kept thing 04, decision 378).
fn kept_search() -> Result<Container<Keep>, Refusal> {
    let stop = Stop { signal: None, within: Duration::try_from(10.seconds())? };
    let keep = Keep { start: Start::Boot, restart: Restart::Always, attempts: Attempts::Unlimited, ready: None, stop };
    let id = Id { name: Name::try_new("search")? };
    Ok(Container { id, image: "<image>".to_owned(), command: None, env: BTreeMap::new(), lifetime: Lifetime::Stable, keep, port: None, on: None })
}

/// The daemon `sync` stating its command alone, resolved: its program present on the host (DESIGN 08.3 row 02), user scope on `local`
/// (DESIGN 08.3 row 03), no limit (DESIGN 08.3 row 07), logs rotated at 50 MB (DESIGN 08.3 row 09), and kept at login, on failure, unlimited,
/// ready once started, and stopped by the signal its supervisor sends by itself within 10 seconds (DESIGN 08.2 rows 01 to 05, 08.2 kept thing 01,
/// decision 378).
fn kept_sync() -> Result<Resolved, Refusal> {
    let stop = Stop { signal: None, within: Duration::try_from(10.seconds())? };
    Ok(Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: CommandLine { program: Program::Bare("sync".to_owned()), arguments: Vec::new() },
        binary: Binary::Present,
        scope: Scope::User,
        env: BTreeMap::new(),
        cwd: None,
        user: None,
        limits: Limits::default(),
        after: BTreeSet::new(),
        logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }) },
        keep: Keep { start: Start::Login, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, stop },
        on: None,
    })
}

// --- [GOLDEN]

#[rstest]
fn bare_document_resolves_with_every_default(#[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let document = golden(include_str!("../fixtures/local-bare/document.json"))?;
    assert_eq!(sorted(resolved(&document, system)), Ok(only(vec![kept_search()?], vec![kept_sync()?])), "the bare golden document on {system:?}");
    Ok(())
}

#[test]
fn full_document_resolves_on_linux_as_it_states() -> Outcome {
    let document = golden(include_str!("../fixtures/local-full/document.json"))?;
    let search = Container {
        id: Id { name: Name::try_new("search")? },
        image: "<image>".to_owned(),
        command: Some(nev!["search".to_owned(), "--serve".to_owned()]),
        env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        lifetime: Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: Some(Renew::Activity) },
        keep: Keep {
            start: Start::Boot,
            restart: Restart::Always,
            attempts: Attempts::Unlimited,
            ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(7700).unwrap() }, within: Duration::try_from(30.seconds())? })),
            stop: Stop { signal: Some(Signal::Int), within: Duration::try_from(1.minute())? },
        },
        port: None,
        on: None,
    };
    let five = Attempts::Count(const { NonZero::new(5).unwrap() });
    let stop = Stop { signal: Some(Signal::Hup), within: Duration::try_from(30.seconds())? };
    let sync = Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: CommandLine { program: Program::Absolute("/opt/sync/sync".to_owned()), arguments: vec!["--watch".to_owned()] },
        binary: Binary::File("./bin/sync".to_owned()),
        scope: Scope::System,
        env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        cwd: Some("/srv/sync".to_owned()),
        user: Some("sync".to_owned()),
        limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: BTreeSet::from([Id { name: Name::try_new("net")? }]),
        logs: Logs { max_size: Size(const { NonZero::new(100_000_000).unwrap() }) },
        keep: Keep { start: Start::Boot, restart: Restart::Always, attempts: five, ready: Some(Ready::Notify), stop },
        on: None,
    };
    let net = Daemon { id: Id { name: Name::try_new("net")? }, command: CommandLine { program: Program::Bare("net".to_owned()), arguments: Vec::new() }, ..kept_sync()? };
    assert_eq!(sorted(resolved(&document, Os::Linux)), Ok(only(vec![search], vec![net, sync])), "the full golden document under systemd");
    Ok(())
}

#[test]
fn full_document_on_a_mac_is_refused_for_each_daemon_field_launchd_cannot_honor() -> Outcome {
    let document = golden(include_str!("../fixtures/local-full/document.json"))?;
    let sync = thing(Kind::Daemon, "sync")?;
    let fields = [Field::Attempts, Field::Ready, Field::Signal, Field::Memory, Field::Cpus, Field::After];
    let want = fields.map(|field| Refusal::Unhonored { subject: sync.clone(), field, by: By::Supervisor(Supervisor::Launchd) });
    assert_eq!(sorted(resolved(&document, Os::Macos)), Err(ordered(want)?), "the full golden document under launchd, each refusal at once");
    Ok(())
}

// --- [EMPTY]

#[rstest]
#[case::no_local(r#"{"schema":"<version>","backend":"tools"}"#)]
#[case::local_of_no_field(r#"{"schema":"<version>","backend":"tools","local":{}}"#)]
#[case::empty_lists(r#"{"schema":"<version>","backend":"tools","local":{"containers":[],"daemons":[]}}"#)]
#[case::docker_alone(r#"{"schema":"<version>","backend":"tools","local":{"docker":{"start":"login"}}}"#)]
fn document_declaring_no_container_or_daemon_resolves_to_none(#[case] document: &str, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    assert_eq!(sorted(resolved(&golden(document)?, system)), Ok(only(Vec::new(), Vec::new())), "document: {document} on {system:?}");
    Ok(())
}

// --- [CONTAINERS]

#[rstest]
#[case::keep_left_out("")]
#[case::keep_of_no_field(r#","keep":{}"#)]
#[case::stable_stated(r#","lifetime":"stable""#)]
#[case::boot_and_always_stated(r#","keep":{"start":"boot","restart":"always"}"#)]
#[case::manual_start_stated(r#","keep":{"start":"manual"}"#, |kept: Keep| Ok(Keep { start: Start::Manual, ..kept }))]
#[case::manual_and_never(
    r#","keep":{"start":"manual","restart":"never"}"#,
    |kept: Keep| Ok(Keep { start: Start::Manual, restart: Restart::Never, ..kept })
)]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#)]
#[case::unlimited_under_on_failure(
    r#","keep":{"start":"manual","restart":"on-failure"}"#,
    |kept: Keep| Ok(Keep { start: Start::Manual, restart: Restart::OnFailure, ..kept })
)]
#[case::count_of_one_under_on_failure(
    r#","keep":{"start":"manual","restart":"on-failure","attempts":1}"#,
    |kept: Keep| Ok(Keep { start: Start::Manual, restart: Restart::OnFailure, attempts: Attempts::Count(NonZero::<u32>::MIN), ..kept })
)]
#[case::largest_count_under_on_failure(
    r#","keep":{"start":"manual","restart":"on-failure","attempts":4294967295}"#,
    |kept: Keep| Ok(Keep { start: Start::Manual, restart: Restart::OnFailure, attempts: Attempts::Count(NonZero::<u32>::MAX), ..kept })
)]
#[case::ready_on_a_port(
    r#","keep":{"ready":{"tcp":7700}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(7700).unwrap() }, .. })), ..kept })
)]
#[case::ready_on_a_request_to_a_stated_port(
    r#","keep":{"ready":{"http":":7700/health"}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Http(HttpProbe { http: ":7700/health".parse()?, .. })), ..kept })
)]
#[case::ready_on_a_command(
    r#","keep":{"ready":{"exec":["true"]}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], .. })), ..kept })
)]
#[case::ready_on_a_command_within_a_time(
    r#","keep":{"ready":{"exec":["true"],"within":"30s"}}"#,
    |kept: Keep| {
        let within = Duration::try_from(30.seconds())?;
        Ok(Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within })), ..kept })
    }
)]
#[case::stop_time_alone(
    r#","keep":{"stop":{"within":"30s"}}"#,
    |kept: Keep| Ok(Keep { stop: Stop { within: Duration::try_from(30.seconds())?, ..kept.stop }, ..kept })
)]
#[case::stop_of_no_field(r#","keep":{"stop":{}}"#)]
#[case::ready_on_a_command_within_the_last_nanosecond_docker_counts(
    r#","keep":{"ready":{"exec":["true"],"within":"9007199254740991ns"}}"#,
    |kept: Keep| {
        let within = Duration::try_from(9_007_199_254_740_991_i64.nanoseconds())?;
        Ok(Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within })), ..kept })
    }
)]
#[case::ready_on_a_command_within_104_days(
    r#","keep":{"ready":{"exec":["true"],"within":"104d"}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], within: Duration::try_from(104.days())? })), ..kept })
)]
#[case::ready_on_a_request_past_what_docker_counts_of_a_command(
    r#","keep":{"ready":{"http":":7700/health","within":"105d"}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Http(HttpProbe { http: ":7700/health".parse()?, within: Duration::try_from(105.days())? })), ..kept })
)]
#[case::ready_on_a_port_past_what_docker_counts(
    r#","keep":{"ready":{"tcp":7700,"within":"105d"}}"#,
    |kept: Keep| Ok(Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(7700).unwrap() }, within: Duration::try_from(105.days())? })), ..kept })
)]
fn container_resolves_each_keep_field_it_leaves_out_to_its_default(
    #[case] fields: &str,
    #[case(default(Ok))] stated: fn(Keep) -> Result<Keep, Refusal>,
    #[values(Os::Macos, Os::Linux)] system: Os,
) -> Outcome {
    let (local, kept) = (search(fields), kept_search()?);
    let want = Container { keep: stated(kept.keep)?, ..kept };
    assert_eq!(resolving(&local, system)?, Ok(only(vec![want], Vec::new())), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
#[case::renewed_by_activity(r#","renew":"activity""#, Some(Renew::Activity))]
#[case::renewed_by_nothing("", None)]
fn expiring_container_keeps_its_lifetime_and_restarts_always(#[case] renewal: &str, #[case] renew: Option<Renew>, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let local = search(&format!(r#","lifetime":{{"expiring":{{"time":"2d"{renewal}}}}}"#));
    let want = Container { lifetime: Lifetime::Expiring { time: Duration::try_from(2.days())?, renew }, ..kept_search()? };
    assert_eq!(resolving(&local, system)?, Ok(only(vec![want], Vec::new())), "local: {local} on {system:?}");
    Ok(())
}

/// An ephemeral container takes the sandbox's row of DESIGN 08.2: it starts by a stated act alone and never restarts (decision 112).
#[rstest]
#[case::lifetime_alone(r#","lifetime":"ephemeral""#)]
#[case::never_stated(r#","lifetime":"ephemeral","keep":{"restart":"never"}"#)]
#[case::manual_stated(r#","lifetime":"ephemeral","keep":{"start":"manual"}"#)]
fn ephemeral_container_starts_by_a_stated_act_alone_and_never_restarts(#[case] fields: &str, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let (local, kept) = (search(fields), kept_search()?);
    let want = Container { lifetime: Lifetime::Ephemeral, keep: Keep { start: Start::Manual, restart: Restart::Never, ..kept.keep }, ..kept };
    assert_eq!(resolving(&local, system)?, Ok(only(vec![want], Vec::new())), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
fn every_signal_stops_a_container_on_either_system(
    #[values(Signal::Hup, Signal::Int, Signal::Quit, Signal::Kill, Signal::Usr1, Signal::Usr2, Signal::Term, Signal::Winch)] signal: Signal,
    #[values(Os::Macos, Os::Linux)] system: Os,
) -> Outcome {
    let (local, kept) = (search(&format!(r#","keep":{{"stop":{{"signal":"{signal}"}}}}"#)), kept_search()?);
    let want = Container { keep: Keep { stop: Stop { signal: Some(signal), ..kept.keep.stop }, ..kept.keep }, ..kept };
    assert_eq!(resolving(&local, system)?, Ok(only(vec![want], Vec::new())), "local: {local} on {system:?}");
    Ok(())
}

/// DESIGN 08.2: Docker refuses `'login'`, `'boot'` under a `restart` other than `'always'`, and `'notify'`, and takes a count of attempts
/// under `'on-failure'` alone (`research/this-computer.md` 0404), and a request that names no port is refused where its container states
/// none (decision 224).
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
#[case::count_with_never_stated(r#","keep":{"start":"manual","restart":"never","attempts":3}"#, vec![Field::Attempts])]
#[case::count_of_an_ephemeral_container(r#","lifetime":"ephemeral","keep":{"attempts":2}"#, vec![Field::Attempts])]
#[case::ready_on_notice(r#","keep":{"ready":"notify"}"#, vec![Field::Ready])]
#[case::ready_on_a_request_that_names_no_port(r#","keep":{"ready":{"http":"/health"}}"#, vec![Field::Ready])]
#[case::boot_under_never_with_a_count(r#","keep":{"start":"boot","restart":"never","attempts":3}"#, vec![Field::Start, Field::Attempts])]
fn container_keep_docker_cannot_honor_is_refused_on_either_system(#[case] fields: &str, #[case] faults: Vec<Field>, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let (local, search) = (search(fields), thing(Kind::Container, "search")?);
    let refused = |field| Refusal::Unhonored { subject: search.clone(), field, by: By::Supervisor(Supervisor::Docker) };
    let want = ordered(faults.into_iter().map(refused))?;
    assert_eq!(resolving(&local, system)?, Err(want), "local: {local} on {system:?}");
    Ok(())
}

/// Decision 224: a request that names no port goes to the `port` its container states, and the probe stays as stated.
#[rstest]
fn container_request_that_names_no_port_goes_to_the_port_its_container_states(#[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let (local, kept) = (search(r#","port":8080,"keep":{"ready":{"http":"/health"}}"#), kept_search()?);
    let ready = Ready::Http(HttpProbe { http: "/health".parse()?, .. });
    let want = Container { port: NonZero::new(8080), keep: Keep { ready: Some(ready), ..kept.keep }, ..kept };
    assert_eq!(resolving(&local, system)?, Ok(only(vec![want], Vec::new())), "local: {local} on {system:?}");
    Ok(())
}

/// DESIGN 08.2 row 04 and decision 359: Docker counts the time of an `{ exec }` probe, its health check, in nanoseconds a create body holds
/// below 2^53, a day counting 24 hours, so 104 days pass and 105 do not.
#[rstest]
#[case::one_nanosecond_past(r#"{"exec":["true"],"within":"9007199254740992ns"}"#)]
#[case::in_days(r#"{"exec":["true"],"within":"105d"}"#)]
fn container_command_probe_past_what_docker_counts_is_refused_on_either_system(#[case] ready: &str, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let local = search(&format!(r#","keep":{{"ready":{ready}}}"#));
    let want = vec![Refusal::Unhonored { subject: thing(Kind::Container, "search")?, field: Field::Within, by: By::Supervisor(Supervisor::Docker) }];
    assert_eq!(resolving(&local, system)?, Err(ordered(want)?), "local: {local} on {system:?}");
    Ok(())
}

// --- [DAEMONS]

#[rstest]
#[case::keep_left_out("")]
#[case::keep_of_no_field(r#","keep":{}"#)]
#[case::user_scope_stated(r#","scope":"user""#)]
#[case::system_scope_stated(
    r#","scope":"system""#,
    |kept: Resolved| Ok(Daemon { scope: Scope::System, keep: Keep { start: Start::Boot, ..kept.keep }, ..kept })
)]
#[case::login_stated(r#","keep":{"start":"login"}"#)]
#[case::manual_start(r#","keep":{"start":"manual"}"#, |kept: Resolved| Ok(Daemon { keep: Keep { start: Start::Manual, ..kept.keep }, ..kept }))]
#[case::manual_under_system_scope(
    r#","scope":"system","keep":{"start":"manual"}"#,
    |kept: Resolved| Ok(Daemon { scope: Scope::System, keep: Keep { start: Start::Manual, ..kept.keep }, ..kept })
)]
#[case::boot_under_system_scope(
    r#","scope":"system","keep":{"start":"boot"}"#,
    |kept: Resolved| Ok(Daemon { scope: Scope::System, keep: Keep { start: Start::Boot, ..kept.keep }, ..kept })
)]
#[case::never_restarts(r#","keep":{"restart":"never"}"#, |kept: Resolved| Ok(Daemon { keep: Keep { restart: Restart::Never, ..kept.keep }, ..kept }))]
#[case::always_restarts(
    r#","keep":{"restart":"always"}"#,
    |kept: Resolved| Ok(Daemon { keep: Keep { restart: Restart::Always, ..kept.keep }, ..kept })
)]
#[case::unlimited_attempts_stated(r#","keep":{"attempts":"unlimited"}"#)]
#[case::ready_on_a_port(
    r#","keep":{"ready":{"tcp":9100}}"#,
    |kept: Resolved| {
        let ready = Ready::Tcp(TcpProbe { tcp: const { NonZero::new(9100).unwrap() }, .. });
        Ok(Daemon { keep: Keep { ready: Some(ready), ..kept.keep }, ..kept })
    }
)]
#[case::ready_on_a_request_to_a_stated_port(
    r#","keep":{"ready":{"http":":9100/metrics"}}"#,
    |kept: Resolved| {
        let ready = Ready::Http(HttpProbe { http: ":9100/metrics".parse()?, .. });
        Ok(Daemon { keep: Keep { ready: Some(ready), ..kept.keep }, ..kept })
    }
)]
#[case::ready_on_a_command(
    r#","keep":{"ready":{"exec":["sync","--check"]}}"#,
    |kept: Resolved| {
        let ready = Ready::Exec(ExecProbe { exec: nev!["sync".to_owned(), "--check".to_owned()], .. });
        Ok(Daemon { keep: Keep { ready: Some(ready), ..kept.keep }, ..kept })
    }
)]
#[case::ready_on_a_command_past_what_docker_counts(
    r#","keep":{"ready":{"exec":["sync","--check"],"within":"105d"}}"#,
    |kept: Resolved| {
        let ready = Ready::Exec(ExecProbe { exec: nev!["sync".to_owned(), "--check".to_owned()], within: Duration::try_from(105.days())? });
        Ok(Daemon { keep: Keep { ready: Some(ready), ..kept.keep }, ..kept })
    }
)]
#[case::term_stated(
    r#","keep":{"stop":{"signal":"TERM"}}"#,
    |kept: Resolved| Ok(Daemon { keep: Keep { stop: Stop { signal: Some(Signal::Term), ..kept.keep.stop }, ..kept.keep }, ..kept })
)]
#[case::stop_time_alone(
    r#","keep":{"stop":{"within":"30s"}}"#,
    |kept: Resolved| Ok(Daemon { keep: Keep { stop: Stop { within: Duration::try_from(30.seconds())?, ..kept.keep.stop }, ..kept.keep }, ..kept })
)]
#[case::open_files_limit_alone(
    r#","limits":{"files":4096}"#,
    |kept: Resolved| Ok(Daemon { limits: Limits { files: NonZero::new(4096), ..kept.limits }, ..kept })
)]
#[case::limits_of_no_field(r#","limits":{}"#)]
#[case::user_under_system_scope(
    r#","scope":"system","user":"backup""#,
    |kept: Resolved| Ok(Daemon { scope: Scope::System, user: Some("backup".to_owned()), keep: Keep { start: Start::Boot, ..kept.keep }, ..kept })
)]
#[case::binary_uploaded(r#","binary":{"file":"./bin/sync"}"#, |kept: Resolved| Ok(Daemon { binary: Binary::File("./bin/sync".to_owned()), ..kept }))]
#[case::variables_and_folder(
    r#","env":{"LOG":"warn"},"cwd":"/srv/sync""#,
    |kept: Resolved| Ok(Daemon { env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]), cwd: Some("/srv/sync".to_owned()), ..kept })
)]
#[case::logs_of_no_field(r#","logs":{}"#)]
#[case::logs_at_a_stated_size(
    r#","logs":{"maxSize":"1GiB"}"#,
    |kept: Resolved| Ok(Daemon { logs: Logs { max_size: Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() }) }, ..kept })
)]
fn daemon_resolves_each_field_it_leaves_out_to_its_default_on_either_system(
    #[case] fields: &str,
    #[case(default(Ok))] stated: fn(Resolved) -> Result<Resolved, Refusal>,
    #[values(Os::Macos, Os::Linux)] system: Os,
) -> Outcome {
    let local = sync(fields);
    assert_eq!(resolving(&local, system)?, Ok(only(Vec::new(), vec![stated(kept_sync()?)?])), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
#[case::count_of_one_attempt(
    r#","keep":{"attempts":1}"#,
    Field::Attempts,
    |kept: Resolved| Ok(Daemon { keep: Keep { attempts: Attempts::Count(NonZero::<u32>::MIN), ..kept.keep }, ..kept })
)]
#[case::largest_count_of_attempts(
    r#","keep":{"attempts":4294967295}"#,
    Field::Attempts,
    |kept: Resolved| Ok(Daemon { keep: Keep { attempts: Attempts::Count(NonZero::<u32>::MAX), ..kept.keep }, ..kept })
)]
#[case::ready_on_notice(
    r#","keep":{"ready":"notify"}"#,
    Field::Ready,
    |kept: Resolved| Ok(Daemon { keep: Keep { ready: Some(Ready::Notify), ..kept.keep }, ..kept })
)]
#[case::memory_limit(
    r#","limits":{"memory":"1GiB"}"#,
    Field::Memory,
    |kept: Resolved| Ok(Daemon { limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), ..kept.limits }, ..kept })
)]
#[case::processor_limit(
    r#","limits":{"cpus":2}"#,
    Field::Cpus,
    |kept: Resolved| Ok(Daemon { limits: Limits { cpus: NonZero::new(2), ..kept.limits }, ..kept })
)]
fn daemon_field_launchd_cannot_honor_is_refused_on_a_mac_and_kept_on_linux(#[case] fields: &str, #[case] field: Field, #[case] stated: fn(Resolved) -> Result<Resolved, Refusal>) -> Outcome {
    let (local, sync) = (sync(fields), thing(Kind::Daemon, "sync")?);
    let refused = vec![Refusal::Unhonored { subject: sync, field, by: By::Supervisor(Supervisor::Launchd) }];
    assert_eq!(resolving(&local, Os::Macos)?, Err(ordered(refused)?), "launchd, local: {local}");
    assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), vec![stated(kept_sync()?)?])), "systemd, local: {local}");
    Ok(())
}

#[rstest]
fn every_signal_but_term_stops_a_daemon_on_linux_and_is_refused_on_a_mac(
    #[values(Signal::Hup, Signal::Int, Signal::Quit, Signal::Kill, Signal::Usr1, Signal::Usr2, Signal::Winch)] signal: Signal,
) -> Outcome {
    let (local, kept) = (sync(&format!(r#","keep":{{"stop":{{"signal":"{signal}"}}}}"#)), kept_sync()?);
    let refused = vec![Refusal::Unhonored { subject: Subject::from(&kept.id), field: Field::Signal, by: By::Supervisor(Supervisor::Launchd) }];
    assert_eq!(resolving(&local, Os::Macos)?, Err(ordered(refused)?), "launchd, local: {local}");
    let want = Daemon { keep: Keep { stop: Stop { signal: Some(signal), ..kept.keep.stop }, ..kept.keep }, ..kept };
    assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), vec![want])), "systemd, local: {local}");
    Ok(())
}

/// DESIGN 08.2: launchd keeps no order of start, and systemd keeps every daemon a daemon starts after.
#[rstest]
#[case::one(&["net"])]
#[case::two(&["cache", "net"])]
fn daemon_after_others_is_refused_on_a_mac_and_kept_whole_on_linux(#[case] after: &[&str]) -> Outcome {
    let ids = after.iter().map(|name| Name::try_new(*name).map(|name| Id { name })).collect::<Result<Vec<_>, _>>()?;
    let listed = ids.iter().map(|id| format!(r#""{id}""#)).collect::<Vec<_>>().join(",");
    let others = ids.iter().map(|id| format!(r#"{{"id":"{id}","command":["{}"]}}"#, id.name));
    let daemons = iter::once(format!(r#"{{"id":"daemon:sync","command":["sync"],"after":[{listed}]}}"#)).chain(others).collect::<Vec<_>>().join(",");
    let local = format!(r#"{{"daemons":[{daemons}]}}"#);
    let sync = thing(Kind::Daemon, "sync")?;
    let refused = vec![Refusal::Unhonored { subject: sync, field: Field::After, by: By::Supervisor(Supervisor::Launchd) }];
    assert_eq!(resolving(&local, Os::Macos)?, Err(ordered(refused)?), "launchd, local: {local}");
    let kept = ids.iter().map(|id| Ok(Daemon { id: id.clone(), command: CommandLine { program: Program::Bare(id.name.to_string()), arguments: Vec::new() }, ..kept_sync()? }));
    let want = kept.chain([Ok(Daemon { after: ids.iter().cloned().collect(), ..kept_sync()? })]).collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), want)), "systemd, local: {local}");
    Ok(())
}

#[rstest]
#[case::user_on_a_mac(Os::Macos, r#","user":"backup""#, vec![(Field::User, Supervisor::Launchd)])]
#[case::user_on_linux(Os::Linux, r#","user":"backup""#, vec![(Field::User, Supervisor::Systemd)])]
#[case::user_under_stated_user_scope_on_a_mac(Os::Macos, r#","scope":"user","user":"backup""#, vec![(Field::User, Supervisor::Launchd)])]
#[case::user_under_stated_user_scope_on_linux(Os::Linux, r#","scope":"user","user":"backup""#, vec![(Field::User, Supervisor::Systemd)])]
#[case::boot_and_user_on_a_mac(
    Os::Macos,
    r#","user":"backup","keep":{"start":"boot"}"#,
    vec![(Field::Start, Supervisor::Launchd), (Field::User, Supervisor::Launchd)]
)]
#[case::boot_and_user_on_linux(Os::Linux, r#","user":"backup","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Systemd), (Field::User, Supervisor::Systemd)])]
#[case::login_under_system_scope_on_a_mac(Os::Macos, r#","scope":"system","keep":{"start":"login"}"#, vec![(Field::Start, Supervisor::Launchd)])]
#[case::login_under_system_scope_on_linux(Os::Linux, r#","scope":"system","keep":{"start":"login"}"#, vec![(Field::Start, Supervisor::Systemd)])]
#[case::boot_under_user_scope_left_out_on_a_mac(Os::Macos, r#","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Launchd)])]
#[case::boot_under_user_scope_left_out_on_linux(Os::Linux, r#","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Systemd)])]
#[case::boot_under_stated_user_scope_on_a_mac(Os::Macos, r#","scope":"user","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Launchd)])]
#[case::boot_under_stated_user_scope_on_linux(Os::Linux, r#","scope":"user","keep":{"start":"boot"}"#, vec![(Field::Start, Supervisor::Systemd)])]
#[case::request_that_names_no_port_on_a_mac(Os::Macos, r#","keep":{"ready":{"http":"/metrics"}}"#, vec![(Field::Ready, Supervisor::Launchd)])]
#[case::request_that_names_no_port_on_linux(Os::Linux, r#","keep":{"ready":{"http":"/metrics"}}"#, vec![(Field::Ready, Supervisor::Systemd)])]
#[case::memory_and_processors_beside_open_files_on_a_mac(
    Os::Macos,
    r#","limits":{"memory":"1GiB","cpus":2,"files":4096}"#,
    vec![(Field::Memory, Supervisor::Launchd), (Field::Cpus, Supervisor::Launchd)]
)]
#[case::count_notice_and_interrupt_on_a_mac(
    Os::Macos,
    r#","keep":{"attempts":3,"ready":"notify","stop":{"signal":"INT"}}"#,
    vec![(Field::Attempts, Supervisor::Launchd), (Field::Ready, Supervisor::Launchd), (Field::Signal, Supervisor::Launchd)]
)]
fn every_daemon_field_its_supervisor_cannot_honor_is_refused_together(#[case] system: Os, #[case] fields: &str, #[case] faults: Vec<(Field, Supervisor)>) -> Outcome {
    let (local, sync) = (sync(fields), thing(Kind::Daemon, "sync")?);
    let refused = |(field, supervisor)| Refusal::Unhonored { subject: sync.clone(), field, by: By::Supervisor(supervisor) };
    let want = ordered(faults.into_iter().map(refused))?;
    assert_eq!(resolving(&local, system)?, Err(want), "local: {local} on {system:?}");
    Ok(())
}

// --- [TOGETHER]

#[rstest]
#[case::on_a_mac(Os::Macos, Supervisor::Launchd, vec![Field::Start, Field::Attempts])]
#[case::on_linux(Os::Linux, Supervisor::Systemd, vec![Field::Start])]
fn every_refusal_of_every_container_and_daemon_is_reported_at_once(#[case] system: Os, #[case] supervisor: Supervisor, #[case] sync_faults: Vec<Field>) -> Outcome {
    let local = r#"{
        "containers":[
            {"id":"container:cache","image":"<image>"},
            {"id":"container:search","image":"<image>","keep":{"start":"login","ready":"notify"}}
        ],
        "daemons":[{"id":"daemon:net","command":["net"],"user":"backup"},{"id":"daemon:sync","command":["sync"],"keep":{"start":"boot","attempts":3}}]
    }"#;
    let (search, net, sync) = (thing(Kind::Container, "search")?, thing(Kind::Daemon, "net")?, thing(Kind::Daemon, "sync")?);
    let want = iter::chain(
        [Field::Start, Field::Ready].map(|field| Refusal::Unhonored { subject: search.clone(), field, by: By::Supervisor(Supervisor::Docker) }),
        [Refusal::Unhonored { subject: net, field: Field::User, by: By::Supervisor(supervisor) }],
    )
    .chain(sync_faults.into_iter().map(|field| Refusal::Unhonored { subject: sync.clone(), field, by: By::Supervisor(supervisor) }));
    assert_eq!(resolving(local, system)?, Err(ordered(want)?), "local: {local} on {system:?}");
    Ok(())
}

#[rstest]
fn refusals_of_local_and_of_the_requests_of_apps_are_reported_at_once(#[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let document = golden(
        r#"{"schema":"<version>","backend":"tools","local":{"containers":[{"id":"container:search","image":"<image>","keep":{"start":"login"}}]},
        "apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"db":{"postgres":{"extensions":["timescaledb"]}}}}]}"#,
    )?;
    let owner = Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new("db")? };
    let want = [
        Refusal::Unhonored { subject: thing(Kind::Container, "search")?, field: Field::Start, by: By::Supervisor(Supervisor::Docker) },
        Refusal::Unhonored { subject: Subject::Owner(owner), field: Field::Extension("timescaledb".to_owned()), by: By::Postgres },
    ];
    assert_eq!(sorted(resolved(&document, system)), Err(ordered(want)?), "a refused container beside a refused database on {system:?}");
    Ok(())
}

/// Decision 255: two processes of `local` that state one port are refused by that port, naming both, since `exec` runs each on this computer,
/// where one port holds one listener, and processes of two ports, or of none, are not.
#[rstest]
#[case::one_port_twice(3000, true)]
#[case::two_ports(3001, false)]
fn processes_of_local_stating_one_port_are_refused_by_it(#[case] api: u16, #[case] refused: bool, #[values(Os::Macos, Os::Linux)] system: Os) -> Outcome {
    let apps = format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"processes":{{"web":{{"port":3000}},"work":{{}}}}}},
        {{"id":"app:api","source":{{"node":{{"folder":"./apps/api"}}}},"processes":{{"web":{{"port":{api}}}}}}},{{"id":"app:docs","source":{{"node":{{"folder":"./apps/docs"}}}}}}]"#
    );
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"tools","apps":{apps}}}"#))?;
    let process = |app: &str, name: &str| -> Result<Subject, Refusal> { Ok(Subject::Process(ProcessReference { app: Id { name: Name::try_new(app)? }, process: Name::try_new(name)? })) };
    let by = nebts![process("portfolio", "web")?, process("api", "web")?];
    let want = if refused { Err(nev![Refusal::Duplicate { subject: Subject::Port(const { NonZero::new(3000).unwrap() }), by }]) } else { Ok(only(Vec::new(), Vec::new())) };
    assert_eq!(sorted(resolved(&document, system)), want, "api on {api}, on {system:?}");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// On Linux every daemon that names no user, starts at no boot under user scope, and at no login under system scope resolves, with its scope
    /// and each `keep` field it states as stated, and each one it leaves out at its default: a start at login under user scope and at boot under
    /// system scope. A boot under user scope is drawn by no case, since systemd refuses it as launchd does (decision 480).
    #[test]
    fn every_daemon_naming_no_user_resolves_on_linux_as_it_states(
        ((scope, unstated), start) in prop_oneof![
            (
                select(&[(None, Start::Login), (Some(("user", Scope::User)), Start::Login)][..]),
                option::of(select(&[("login", Start::Login), ("manual", Start::Manual)][..])),
            ),
            (Just((Some(("system", Scope::System)), Start::Boot)), option::of(select(&[("boot", Start::Boot), ("manual", Start::Manual)][..]))),
        ],
        restart in option::of(select(&[("never", Restart::Never), ("on-failure", Restart::OnFailure), ("always", Restart::Always)][..])),
        attempts in option::of(prop_oneof![Just(Attempts::Unlimited), any::<NonZero<u32>>().prop_map(Attempts::Count)]),
        ready in option::of(select(vec![
            (r#""notify""#, Ready::Notify),
            (r#"{"tcp":5432}"#, Ready::Tcp(TcpProbe { tcp: const { NonZero::new(5432).unwrap() }, .. })),
            (r#"{"exec":["true"]}"#, Ready::Exec(ExecProbe { exec: nev!["true".to_owned()], .. })),
        ])),
        signal in option::of(select(&[
            ("HUP", Signal::Hup), ("INT", Signal::Int), ("QUIT", Signal::Quit), ("KILL", Signal::Kill),
            ("USR1", Signal::Usr1), ("USR2", Signal::Usr2), ("TERM", Signal::Term), ("WINCH", Signal::Winch),
        ][..])),
        seconds in option::of(1_i64..=86_400),
    ) {
        let stop_fields = [signal.map(|(word, _)| format!(r#""signal":"{word}""#)), seconds.map(|seconds| format!(r#""within":"{seconds}s""#))];
        let stop_fields = stop_fields.into_iter().flatten().collect::<Vec<_>>();
        let keep = [
            start.map(|(word, _)| format!(r#""start":"{word}""#)),
            restart.map(|(word, _)| format!(r#""restart":"{word}""#)),
            attempts.map(|attempts| match attempts {
                Attempts::Unlimited => r#""attempts":"unlimited""#.to_owned(),
                Attempts::Count(count) => format!(r#""attempts":{count}"#),
            }),
            ready.as_ref().map(|(text, _)| format!(r#""ready":{text}"#)),
            (!stop_fields.is_empty()).then(|| format!(r#""stop":{{{}}}"#, stop_fields.join(","))),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(",");
        let local = sync(&format!(r#"{},"keep":{{{keep}}}"#, match scope {
            Some((word, _)) => format!(r#","scope":"{word}""#),
            None => String::new(),
        }));
        let want = Daemon {
            scope: scope.map_or(Scope::User, |(_, scope)| scope),
            keep: Keep {
                start: start.map_or(unstated, |(_, start)| start),
                restart: restart.map_or(Restart::OnFailure, |(_, restart)| restart),
                attempts: attempts.unwrap_or(Attempts::Unlimited),
                ready: ready.map(|(_, ready)| ready),
                stop: Stop { signal: signal.map(|(_, signal)| signal), within: Duration::try_from(seconds.unwrap_or(10).seconds())? },
            },
            ..kept_sync()?
        };
        prop_assert_eq!(resolving(&local, Os::Linux)?, Ok(only(Vec::new(), vec![want])), "local: {}", local);
    }

    /// A document of containers alone resolves alike on a Mac and on Linux, since Docker keeps a container on both, and any refusal of it is
    /// Docker's, never launchd's or systemd's.
    #[test]
    fn every_container_resolves_alike_on_a_mac_and_on_linux(
        (lifetime, restart) in prop_oneof![
            (
                select(&[
                    "", r#","lifetime":"stable""#, r#","lifetime":{"expiring":{"time":"2d"}}"#,
                    r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#,
                ][..]),
                select(&["", r#""restart":"never","#, r#""restart":"on-failure","#, r#""restart":"always","#][..]),
            ),
            (Just(r#","lifetime":"ephemeral""#), select(&["", r#""restart":"never","#][..])),
        ],
        start in select(&["", r#""start":"boot","#, r#""start":"login","#, r#""start":"manual","#][..]),
        attempts in select(&["", r#""attempts":"unlimited","#, r#""attempts":1,"#, r#""attempts":3,"#][..]),
        ready in select(&[
            "", r#""ready":"notify","#, r#""ready":{"tcp":7700},"#, r#""ready":{"http":":7700/health"},"#, r#""ready":{"http":"/health"},"#,
            r#""ready":{"exec":["true"]},"#,
        ][..]),
        stop in select(&[
            r#""stop":{}"#, r#""stop":{"within":"30s"}"#, r#""stop":{"signal":"HUP"}"#, r#""stop":{"signal":"TERM"}"#, r#""stop":{"signal":"WINCH"}"#,
        ][..]),
    ) {
        let local = search(&format!(r#"{lifetime},"keep":{{{start}{restart}{attempts}{ready}{stop}}}"#));
        let document = with_local(&local)?;
        let mac = sorted(resolved(&document, Os::Macos));
        prop_assert_eq!(&mac, &sorted(resolved(&document, Os::Linux)), "local: {}", local);
        let other = mac.err().into_iter().flatten().filter(|refusal| !matches!(refusal, Refusal::Unhonored { subject: _, field: _, by: By::Supervisor(Supervisor::Docker) }));
        prop_assert_eq!(other.collect::<Vec<_>>(), Vec::new(), "local: {}", local);
    }
}
