//! Shapes of `local`: what a writer states for this computer decodes into the model unchanged, and what a document alone breaks is refused by its subject.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, ToSpan as _};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_document::{Binary, CommandLine, Container, Daemon, Docker, DockerStart, Document, DocumentError, Limits, Local, Logs, Program, Schema, Scope, decoded};
use zirbana_types::{
    Attempts, By, Duration, ExecProbe, Field, Http, HttpPath, HttpProbe, Id, Keep, Kind, Lifetime, Name, Ready, Refusal, Renew, Restart, Rule, Signal, Size, Start, Stop, Subject, TcpProbe,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, Box<dyn core::error::Error>> { Ok(decoded(document.replace("<version>", VERSION).as_bytes())?) }

#[test]
fn this_computer_with_docker_a_container_and_a_daemon_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("tools")?,
        account: None,
        environments: Vec::new(),
        apps: Vec::new(),
        local: Some(Local {
            docker: Docker { cpus: NonZero::new(4), memory: Some(Size(const { NonZero::new(8 * 1024 * 1024 * 1024).unwrap() })), start: Some(DockerStart::Login) },
            containers: vec![Container {
                id: Id { name: Name::try_new("scratch")? },
                image: "<image>".to_owned(),
                command: None,
                env: BTreeMap::new(),
                lifetime: Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: Some(Renew::Activity) },
                keep: Keep::default(),
                port: None,
                on: None,
            }],
            daemons: vec![Daemon {
                id: Id { name: Name::try_new("sync")? },
                command: CommandLine { program: Program::Absolute("/opt/sync/sync".to_owned()), arguments: vec!["--watch".to_owned()] },
                binary: Binary::Present,
                scope: None,
                env: BTreeMap::new(),
                cwd: None,
                user: None,
                limits: Limits::default(),
                after: BTreeSet::new(),
                logs: Logs::default(),
                keep: Keep { start: Some(Start::Login), restart: Some(Restart::OnFailure), ..Keep::default() },
                on: None,
            }],
        }),
    };
    assert_eq!(golden(include_str!("../fixtures/local/document.json"))?, want, "the first sketch of `SHAPE.md` section 03.4");
    Ok(())
}

#[test]
fn kept_daemon_and_container_with_probes_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("tools")?,
        account: None,
        environments: Vec::new(),
        apps: Vec::new(),
        local: Some(Local {
            docker: Docker::default(),
            containers: vec![Container {
                id: Id { name: Name::try_new("search")? },
                image: "<image>".to_owned(),
                command: None,
                env: BTreeMap::new(),
                lifetime: Lifetime::Stable,
                keep: Keep {
                    restart: Some(Restart::Always),
                    ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(8080), path: HttpPath::try_new("/health")? }, .. })),
                    ..Keep::default()
                },
                port: None,
                on: None,
            }],
            daemons: vec![Daemon {
                id: Id { name: Name::try_new("exporter")? },
                command: CommandLine { program: Program::Bare("exporter".to_owned()), arguments: Vec::new() },
                binary: Binary::File("./bin/exporter".to_owned()),
                scope: None,
                env: BTreeMap::new(),
                cwd: None,
                user: None,
                limits: Limits::default(),
                after: BTreeSet::new(),
                logs: Logs::default(),
                keep: Keep {
                    restart: Some(Restart::Always),
                    ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: Duration::try_from(30.seconds())? })),
                    ..Keep::default()
                },
                on: None,
            }],
        }),
    };
    assert_eq!(golden(include_str!("../fixtures/keep/document.json"))?, want, "the rows of the second sketch of `SHAPE.md` section 03.4, under `local`");
    Ok(())
}

/// A document whose `local` holds these fields, decoded.
fn with_local(fields: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{fields}}}"#).as_bytes()) }

/// The path of the field a document of these `local` fields is refused at, or what it decoded into.
fn fault(fields: &str) -> Result<Document, String> {
    with_local(fields).map_err(|error| match error {
        DocumentError::Shape(source) => source.path().to_string(),
        DocumentError::Rules(refusals) => format!("no field, and rules across fields: {refusals:?}"),
    })
}

/// `keep` of a daemon that states this one, decoded.
fn kept(keep: &str) -> Result<Option<Keep>, String> {
    fault(&format!(r#"{{"daemons":[{{"id":"daemon:sync","command":["sync"],"keep":{keep}}}]}}"#))
        .map(|document| document.local.and_then(|local| local.daemons.into_iter().next()).map(|daemon| daemon.keep))
}

#[rstest]
#[case::field_local_does_not_hold(r#"{"machines":[]}"#, "local.machines")]
#[case::docker_field_it_does_not_hold(r#"{"docker":{"mounts":[]}}"#, "local.docker.mounts")]
#[case::docker_start_outside_its_words(r#"{"docker":{"start":"always"}}"#, "local.docker.start")]
#[case::docker_start_at_boot(r#"{"docker":{"start":"boot"}}"#, "local.docker.start")]
#[case::docker_start_by_hand(r#"{"docker":{"start":"manual"}}"#, "local.docker.start")]
#[case::docker_start_as_a_tagged_word(r#"{"docker":{"start":{"login":null}}}"#, "local.docker.start")]
#[case::memory_as_a_number(r#"{"docker":{"memory":8192}}"#, "local.docker.memory")]
#[case::no_processors(r#"{"docker":{"cpus":0}}"#, "local.docker.cpus")]
#[case::processors_past_the_most(r#"{"docker":{"cpus":65536}}"#, "local.docker.cpus")]
#[case::fraction_of_a_processor(r#"{"docker":{"cpus":1.5}}"#, "local.docker.cpus")]
#[case::container_without_image(r#"{"containers":[{"id":"container:search"}]}"#, "local.containers[0]")]
#[case::container_with_a_field_it_does_not_hold(r#"{"containers":[{"id":"container:search","image":"<image>","restart":"always"}]}"#, "local.containers[0].restart")]
#[case::container_with_a_daemons_identity(r#"{"containers":[{"id":"daemon:search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_without_its_kind(r#"{"containers":[{"id":"search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_with_its_kind_capitalized(r#"{"containers":[{"id":"Container:search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_with_a_refused_name(r#"{"containers":[{"id":"container:Search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::container_with_an_empty_command(r#"{"containers":[{"id":"container:search","image":"<image>","command":[]}]}"#, "local.containers[0].command")]
#[case::lifetime_outside_its_words(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":"forever"}]}"#, "local.containers[0].lifetime")]
#[case::ephemeral_as_a_tagged_word(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"ephemeral":null}}]}"#, "local.containers[0].lifetime")]
#[case::stable_as_a_tagged_word(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"stable":null}}]}"#, "local.containers[0].lifetime")]
#[case::lifetime_of_two_forms(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d"},"stable":null}}]}"#, "local.containers[0].lifetime")]
#[case::expiring_as_a_list(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":["2d","activity"]}}]}"#, "local.containers[0].lifetime.expiring")]
#[case::expiring_without_its_time(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":{"renew":"activity"}}}]}"#, "local.containers[0].lifetime.expiring")]
#[case::renew_as_a_tagged_word(
    r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d","renew":{"activity":null}}}}]}"#,
    "local.containers[0].lifetime.expiring.renew"
)]
#[case::renew_outside_its_words(
    r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d","renew":"traffic"}}}]}"#,
    "local.containers[0].lifetime.expiring.renew"
)]
#[case::expiring_with_a_field_it_does_not_hold(
    r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d","after":"1d"}}}]}"#,
    "local.containers[0].lifetime.expiring.after"
)]
#[case::container_with_a_repeated_variable(r#"{"containers":[{"id":"container:search","image":"<image>","env":{"MODE":"a","MODE":"b"}}]}"#, "local.containers[0].env")]
#[case::daemon_with_a_repeated_variable(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"env":{"MODE":"a","MODE":"b"}}]}"#, "local.daemons[0].env")]
#[case::daemon_without_command(r#"{"daemons":[{"id":"daemon:sync"}]}"#, "local.daemons[0]")]
#[case::daemon_with_an_empty_command(r#"{"daemons":[{"id":"daemon:sync","command":[]}]}"#, "local.daemons[0].command")]
#[case::daemon_with_a_lifetime(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"lifetime":"stable"}]}"#, "local.daemons[0].lifetime")]
#[case::daemon_with_a_containers_identity(r#"{"daemons":[{"id":"container:sync","command":["sync"]}]}"#, "local.daemons[0].id")]
#[case::binary_outside_its_words(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"absent"}]}"#, "local.daemons[0].binary")]
#[case::binary_in_capitals(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"Present"}]}"#, "local.daemons[0].binary")]
#[case::scope_outside_its_words(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":"root"}]}"#, "local.daemons[0].scope")]
#[case::scope_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":{"system":null}}]}"#, "local.daemons[0].scope")]
#[case::binary_present_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"present":null}}]}"#, "local.daemons[0].binary.present")]
#[case::binary_file_as_a_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"file"}]}"#, "local.daemons[0].binary")]
#[case::binary_file_without_its_path(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"file":null}}]}"#, "local.daemons[0].binary.file")]
#[case::after_a_container(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["container:sync"]}]}"#, "local.daemons[0].after[0]")]
// A daemon is after another once (open row [39] of `STANDARD.md` section 08).
#[case::after_one_daemon_twice(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn","daemon:vpn"]}]}"#, "local.daemons[0].after")]
// A program holding `/` that does not begin with it is refused at its own item, and an argument at its own (DESIGN [383], [441]).
#[case::program_from_a_folder_inside(r#"{"daemons":[{"id":"daemon:sync","command":["bin/sync","a"]}]}"#, "local.daemons[0].command[0]")]
#[case::program_from_its_own_folder(r#"{"daemons":[{"id":"daemon:sync","command":["./sync"]}]}"#, "local.daemons[0].command[0]")]
#[case::program_of_no_text(r#"{"daemons":[{"id":"daemon:sync","command":[""]}]}"#, "local.daemons[0].command[0]")]
#[case::argument_that_is_no_text(r#"{"daemons":[{"id":"daemon:sync","command":["sync",5]}]}"#, "local.daemons[0].command[1]")]
#[case::command_as_text(r#"{"daemons":[{"id":"daemon:sync","command":"sync"}]}"#, "local.daemons[0].command")]
#[case::limit_it_does_not_hold(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"swap":"1GiB"}}]}"#, "local.daemons[0].limits.swap")]
#[case::processors_of_a_daemon_past_the_most(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"cpus":65536}}]}"#, "local.daemons[0].limits.cpus")]
#[case::no_open_files(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"files":0}}]}"#, "local.daemons[0].limits.files")]
#[case::open_files_past_the_most(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"files":4294967296}}]}"#, "local.daemons[0].limits.files")]
#[case::logs_of_no_size(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"max":"0 MB"}}]}"#, "local.daemons[0].logs.max")]
#[case::logs_with_a_field_it_does_not_hold(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"rotate":true}}]}"#, "local.daemons[0].logs.rotate")]
#[case::docker_as_a_list(r#"{"docker":[4,null,null]}"#, "local.docker")]
#[case::container_as_a_list(r#"{"containers":[["container:search","<image>",null,{},"stable",{},null,null]]}"#, "local.containers[0]")]
#[case::keep_of_a_container_as_a_list(r#"{"containers":[{"id":"container:search","image":"<image>","keep":[null,"always","unlimited",null,{}]}]}"#, "local.containers[0].keep")]
#[case::daemon_as_a_list(r#"{"daemons":[["daemon:sync",["sync"],"present",null,{},null,null,{},[],{},{},null]]}"#, "local.daemons[0]")]
#[case::limits_as_a_list(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":[null,2,null]}]}"#, "local.daemons[0].limits")]
#[case::logs_as_a_list(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":["70 MB"]}]}"#, "local.daemons[0].logs")]
#[case::docker_of_null(r#"{"docker":null}"#, "local.docker")]
#[case::lifetime_of_null(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":null}]}"#, "local.containers[0].lifetime")]
#[case::binary_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":null}]}"#, "local.daemons[0].binary")]
#[case::limits_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":null}]}"#, "local.daemons[0].limits")]
#[case::logs_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":null}]}"#, "local.daemons[0].logs")]
#[case::keep_of_a_container_of_null(r#"{"containers":[{"id":"container:search","image":"<image>","keep":null}]}"#, "local.containers[0].keep")]
#[case::keep_of_a_daemon_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"keep":null}]}"#, "local.daemons[0].keep")]
fn refused_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_eq!(fault(fields).map(|_| ()), Err(path.to_owned()), "local: {fields}");
}

#[rstest]
#[case::start_outside_its_words(r#"{"start":"reboot"}"#, "local.daemons[0].keep.start")]
#[case::start_as_a_tagged_word(r#"{"start":{"boot":null}}"#, "local.daemons[0].keep.start")]
#[case::restart_as_a_tagged_word(r#"{"restart":{"always":null}}"#, "local.daemons[0].keep.restart")]
#[case::signal_as_a_tagged_word(r#"{"stop":{"signal":{"TERM":null}}}"#, "local.daemons[0].keep.stop.signal")]
#[case::restart_in_snake_case(r#"{"restart":"on_failure"}"#, "local.daemons[0].keep.restart")]
#[case::no_attempts(r#"{"attempts":0}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_past_the_most(r#"{"attempts":4294967296}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_as_a_tagged_word(r#"{"attempts":{"unlimited":null}}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_outside_its_words(r#"{"attempts":"infinite"}"#, "local.daemons[0].keep.attempts")]
#[case::ready_outside_its_words(r#"{"ready":"started"}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_two_probes(r#"{"ready":{"http":"/health","tcp":9100}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_http_and_exec(r#"{"ready":{"http":"/health","exec":["check"]}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_tcp_and_exec(r#"{"ready":{"tcp":9100,"exec":["check"]}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_no_probe(r#"{"ready":{"within":"30s"}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_no_probe_and_no_fields(r#"{"ready":{}}"#, "local.daemons[0].keep.ready")]
#[case::http_of_null_beside_tcp(r#"{"ready":{"http":null,"tcp":5432}}"#, "local.daemons[0].keep.ready.http")]
#[case::tcp_of_null_beside_http(r#"{"ready":{"http":"/health","tcp":null}}"#, "local.daemons[0].keep.ready.tcp")]
#[case::exec_of_null_beside_tcp(r#"{"ready":{"tcp":5432,"exec":null}}"#, "local.daemons[0].keep.ready.exec")]
#[case::tcp_on_no_port(r#"{"ready":{"tcp":0}}"#, "local.daemons[0].keep.ready.tcp")]
#[case::tcp_past_the_highest_port(r#"{"ready":{"tcp":65536}}"#, "local.daemons[0].keep.ready.tcp")]
#[case::exec_of_no_command(r#"{"ready":{"exec":[]}}"#, "local.daemons[0].keep.ready.exec")]
#[case::probe_with_a_refused_within(r#"{"ready":{"http":"/health","within":"0s"}}"#, "local.daemons[0].keep.ready.within")]
#[case::probe_with_a_field_it_does_not_hold(r#"{"ready":{"http":"/health","port":9100}}"#, "local.daemons[0].keep.ready.port")]
#[case::signal_with_its_prefix(r#"{"stop":{"signal":"SIGTERM"}}"#, "local.daemons[0].keep.stop.signal")]
#[case::signal_in_lowercase(r#"{"stop":{"signal":"term"}}"#, "local.daemons[0].keep.stop.signal")]
#[case::field_keep_does_not_hold(r#"{"backoff":"10s"}"#, "local.daemons[0].keep.backoff")]
#[case::keep_as_a_list(r#"[null,"always","unlimited",null,{}]"#, "local.daemons[0].keep")]
#[case::stop_as_a_list(r#"{"stop":["INT","30s"]}"#, "local.daemons[0].keep.stop")]
#[case::stop_with_a_field_it_does_not_hold(r#"{"stop":{"grace":"10s"}}"#, "local.daemons[0].keep.stop.grace")]
#[case::attempts_of_null(r#"{"attempts":null}"#, "local.daemons[0].keep.attempts")]
#[case::stop_of_null(r#"{"stop":null}"#, "local.daemons[0].keep.stop")]
#[case::stop_time_of_null(r#"{"stop":{"within":null}}"#, "local.daemons[0].keep.stop.within")]
#[case::probe_time_of_null(r#"{"ready":{"tcp":5432,"within":null}}"#, "local.daemons[0].keep.ready.within")]
fn refused_keep_field_is_named_by_its_path(#[case] keep: &str, #[case] path: &str) {
    assert_eq!(kept(keep), Err(path.to_owned()), "keep: {keep}");
}

#[rstest]
#[case::unlimited_attempts(r#"{"attempts":"unlimited"}"#, Keep { attempts: Attempts::Unlimited, ..Keep::default() })]
#[case::count_of_attempts(r#"{"attempts":3}"#, Keep { attempts: Attempts::Count(const { NonZero::new(3).unwrap() }), ..Keep::default() })]
#[case::ready_on_notice(r#"{"ready":"notify"}"#, Keep { ready: Some(Ready::Notify), ..Keep::default() })]
#[case::ready_on_the_highest_port(r#"{"ready":{"tcp":65535}}"#, Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: NonZero::<u16>::MAX, .. })), ..Keep::default() })]
#[case::ready_on_a_command(
    r#"{"ready":{"exec":["pg_isready","-q"]}}"#,
    Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["pg_isready".to_owned(), "-q".to_owned()], .. })), ..Keep::default() }
)]
#[case::stop_by_signal(r#"{"stop":{"signal":"INT"}}"#, Keep { stop: Stop { signal: Some(Signal::Int), ..Stop::default() }, ..Keep::default() })]
#[case::manual_start_and_no_restart(r#"{"start":"manual","restart":"never"}"#, Keep { start: Some(Start::Manual), restart: Some(Restart::Never), ..Keep::default() })]
fn stated_keep_decodes_as_written(#[case] keep: &str, #[case] want: Keep) {
    assert_eq!(kept(keep), Ok(Some(want)), "keep: {keep}");
}

#[rstest]
#[case::http(r#"{"ready":{"http":"/health"}}"#)]
#[case::tcp(r#"{"ready":{"tcp":5432}}"#)]
#[case::exec(r#"{"ready":{"exec":["true"]}}"#)]
fn probe_stating_no_time_waits_sixty_seconds(#[case] keep: &str) -> Result<(), String> {
    let within = kept(keep)?.and_then(|keep| keep.ready).and_then(|ready| match ready {
        Ready::Http(HttpProbe { http: _, within }) | Ready::Tcp(TcpProbe { tcp: _, within }) | Ready::Exec(ExecProbe { exec: _, within }) => Some(*within.as_ref()),
        Ready::Notify => None,
    });
    assert_eq!(within, Some(SignedDuration::from_mins(1)), "decision 222: a probe with no `within` waits 60 seconds, keep: {keep}");
    Ok(())
}

#[rstest]
#[case::seconds("30s", SignedDuration::from_secs(30))]
#[case::days("2d", SignedDuration::from_hours(48))]
#[case::words("2 days", SignedDuration::from_hours(48))]
#[case::weeks("1w", SignedDuration::from_hours(168))]
#[case::units_together("1h 30m", SignedDuration::from_mins(90))]
#[case::fraction_of_the_smallest_unit("1.5s", SignedDuration::from_millis(1_500))]
#[case::iso_8601("PT30S", SignedDuration::from_secs(30))]
fn time_reads_as_jiff_reads_it(#[case] text: &str, #[case] want: SignedDuration) -> Result<(), String> {
    let within = kept(&format!(r#"{{"stop":{{"within":"{text}"}}}}"#))?.map(|keep| *keep.stop.within.as_ref());
    assert_eq!(within, Some(want), "within: {text}, a day counting 24 hours");
    Ok(())
}

/// A time reaches Docker, launchd, and systemd in whole seconds, rounded up (decision 220). The largest time sums jiff's largest count of each unit
/// below a month: 631,106,985,600 seconds of weeks, six times 631,107,417,600 of days to microseconds, and 9,223,372,036.854775807 of nanoseconds.
#[rstest]
#[case::whole_second("1s", 1)]
#[case::a_nanosecond_past_a_second("1s 1ns", 2)]
#[case::a_nanosecond_short_of_a_second("999999999ns", 1)]
#[case::largest("1043497w 7304484d 175307616h 10518456960m 631107417600s 631107417600000ms 631107417600000000us 9223372036854775807ns", 4_426_974_863_237)]
fn time_counts_whole_seconds_rounded_up(#[case] text: &str, #[case] want: i64) -> Result<(), String> {
    let seconds = kept(&format!(r#"{{"stop":{{"within":"{text}"}}}}"#))?.map(|keep| keep.stop.within.seconds());
    assert_eq!(seconds, Some(want), "within: {text}");
    Ok(())
}

#[rstest]
#[case::zero("0s")]
#[case::negative("-30s")]
#[case::in_the_past("30s ago")]
#[case::number_without_unit("30")]
#[case::unit_jiff_does_not_know("30 parsecs")]
#[case::empty("")]
#[case::months("1mo")]
#[case::years("1y")]
#[case::months_in_iso_8601("P1M")]
#[case::days_beside_a_month("1mo 2d")]
fn time_outside_the_grammar_not_above_zero_or_of_months_or_years_is_refused(#[case] text: &str) {
    assert_eq!(kept(&format!(r#"{{"stop":{{"within":"{text}"}}}}"#)), Err("local.daemons[0].keep.stop.within".to_owned()), "within: {text}");
}

#[rstest]
#[case::zero(0.seconds(), "0s")]
#[case::months(1.month(), "1mo")]
#[case::years(2.years(), "2y")]
fn time_refused_is_named_by_its_canonical_text(#[case] span: jiff::Span, #[case] canonical: &str) {
    assert_eq!(Duration::try_from(span), Err(Refusal::Value { rule: Rule::Duration, found: canonical.to_owned() }), "time: {canonical}");
}

#[rstest]
#[case::iec_unit("8GiB", 8 * 1024 * 1024 * 1024)]
#[case::si_unit_after_a_space("50 MB", 50_000_000)]
#[case::unit_in_lowercase("50mb", 50_000_000)]
#[case::unit_of_one_letter("2K", 2_000)]
#[case::iec_unit_of_two_letters("2Ki", 2_048)]
#[case::fraction("1.5GiB", 1_610_612_736)]
#[case::bytes_without_unit("512", 512)]
#[case::largest_count_of_bytes("18446744073709551615", u64::MAX)]
#[case::largest_count_of_bytes_with_its_unit("18446744073709551615 B", u64::MAX)]
#[case::largest_count_of_bytes_with_its_unit_in_lowercase("18446744073709551615 b", u64::MAX)]
fn size_reads_as_bytesize_reads_it(#[case] text: &str, #[case] bytes: u64) -> Result<(), Box<dyn core::error::Error>> {
    let docker = fault(&format!(r#"{{"docker":{{"memory":"{text}"}}}}"#))?.local.map(|local| local.docker);
    let memory = Size(NonZero::new(bytes).ok_or("each case holds bytes above zero")?);
    assert_eq!(docker, Some(Docker { memory: Some(memory), ..Docker::default() }), "memory: {text}, and no field it leaves out filled");
    Ok(())
}

#[rstest]
#[case::zero_bytes("0")]
#[case::zero_of_a_unit("0 GiB")]
#[case::less_than_a_byte("0.5 B")]
#[case::unit_bytesize_does_not_know("8 GiBs")]
#[case::unit_alone("GiB")]
#[case::negative("-1GiB")]
#[case::space_before("  8GiB")]
#[case::space_after("8GiB ")]
#[case::comma_as_the_decimal_mark("1,5GiB")]
#[case::past_the_largest_count_of_bytes("18446744073709551616 B")]
#[case::past_the_largest_count_in_a_unit("100 EiB")]
#[case::past_the_largest_count_in_a_fraction("16.5 EiB")]
fn size_outside_the_grammar_or_not_above_zero_is_refused_as_written(#[case] text: &str) {
    assert_eq!(text.parse::<Size>(), Err(Refusal::Value { rule: Rule::Size, found: text.to_owned() }), "size: {text}");
    assert_eq!(fault(&format!(r#"{{"docker":{{"memory":"{text}"}}}}"#)).map(|_| ()), Err("local.docker.memory".to_owned()), "memory: {text}");
}

#[rstest]
#[case::path_alone("/health", None, "/health")]
#[case::port_and_path(":9100/metrics", Some(9100), "/metrics")]
#[case::highest_port_and_root(":65535/", Some(65_535), "/")]
#[case::path_with_a_query("/health?full=1", None, "/health?full=1")]
fn http_probe_reads_as_a_path_with_an_optional_port(#[case] text: &str, #[case] port: Option<u16>, #[case] path: &str) -> Result<(), String> {
    let ready = kept(&format!(r#"{{"ready":{{"http":"{text}"}}}}"#))?.and_then(|keep| keep.ready);
    let read = match &ready {
        Some(Ready::Http(HttpProbe { http, within: _ })) => Some((http.port.map(NonZero::get), http.path.as_ref())),
        Some(Ready::Notify | Ready::Tcp(_) | Ready::Exec(_)) | None => None,
    };
    assert_eq!(read, Some((port, path)), "http: {text}");
    Ok(())
}

#[rstest]
#[case::port_zero(":0/health")]
#[case::port_above_the_highest(":65536/health")]
#[case::port_without_path(":9100")]
#[case::path_without_slash("health")]
#[case::empty("")]
#[case::port_of_letters(":http/health")]
#[case::port_with_a_sign(":+9100/health")]
#[case::colon_without_port(":/health")]
#[case::space_in_the_path("/he alth")]
#[case::control_character_in_the_path("/he\u{7f}alth")]
fn http_probe_outside_the_grammar_is_refused(#[case] text: &str) {
    assert_eq!(kept(&format!(r#"{{"ready":{{"http":"{text}"}}}}"#)), Err("local.daemons[0].keep.ready.http".to_owned()), "http: {text}");
    assert_eq!(text.parse::<Http>(), Err(Refusal::Value { rule: Rule::Http, found: text.to_owned() }), "http as written: {text}");
}

#[rstest]
#[case::ephemeral(r#""ephemeral""#, Lifetime::Ephemeral)]
#[case::stable(r#""stable""#, Lifetime::Stable)]
fn lifetime_word_decodes_as_written(#[case] lifetime: &str, #[case] want: Lifetime) -> Result<(), String> {
    let decoded = fault(&format!(r#"{{"containers":[{{"id":"container:search","image":"<image>","lifetime":{lifetime}}}]}}"#))?;
    assert_eq!(decoded.local.and_then(|local| local.containers.into_iter().next()).map(|container| container.lifetime), Some(want), "lifetime: {lifetime}");
    Ok(())
}

#[test]
fn daemon_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"daemons":[
        {"id":"daemon:sync","command":["sync"],"binary":"present","scope":"system","env":{"LOG":"warn"},"cwd":"/srv/sync","user":"sync",
         "limits":{"memory":"1GiB","cpus":65535,"files":4294967295},"after":["daemon:net"],"logs":{"max":"70 MB"},"keep":{"start":"boot"}},
        {"id":"daemon:net","command":["net"]}
    ]}"#;
    let want = Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: CommandLine { program: Program::Bare("sync".to_owned()), arguments: Vec::new() },
        binary: Binary::Present,
        scope: Some(Scope::System),
        env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        cwd: Some("/srv/sync".to_owned()),
        user: Some("sync".to_owned()),
        limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), cpus: Some(NonZero::<u16>::MAX), files: Some(NonZero::<u32>::MAX) },
        after: BTreeSet::from([Id { name: Name::try_new("net")? }]),
        logs: Logs { max: Size(const { NonZero::new(70_000_000).unwrap() }) },
        keep: Keep { start: Some(Start::Boot), ..Keep::default() },
        on: None,
    };
    assert_eq!(fault(fields)?.local.and_then(|local| local.daemons.into_iter().next()), Some(want), "local: {fields}");
    Ok(())
}

#[rstest]
#[case::path_from_the_root(r#"["/opt/sync/sync","--x=./a"]"#, CommandLine { program: Program::Absolute("/opt/sync/sync".to_owned()), arguments: vec!["--x=./a".to_owned()] })]
#[case::name_alone(r#"["sync"]"#, CommandLine { program: Program::Bare("sync".to_owned()), arguments: Vec::new() })]
fn daemon_command_decodes_into_its_program_and_its_arguments(#[case] command: &str, #[case] want: CommandLine) -> Result<(), String> {
    let fields = format!(r#"{{"daemons":[{{"id":"daemon:sync","command":{command}}}]}}"#);
    let got = fault(&fields)?.local.and_then(|local| local.daemons.into_iter().next()).map(|daemon| daemon.command);
    // DESIGN [441]: an argument holding `/` is kept as written, since the rule reads the program alone.
    assert_eq!(got, Some(want), "command: {command}");
    Ok(())
}

#[rstest]
#[case::path_from_a_folder_inside("bin/sync")]
#[case::path_from_its_own_folder("./sync")]
#[case::path_ending_in_its_folder("sync/")]
#[case::program_of_no_text("")]
fn program_neither_a_name_nor_a_path_from_the_root_is_refused(#[case] text: &str) {
    assert_eq!(text.parse::<Program>(), Err(Refusal::Value { rule: Rule::Program, found: text.to_owned() }), "DESIGN [441]: program {text:?}");
}

/// Each rule across fields a document of these `local` fields breaks, or `None` when it breaks none.
fn broken(fields: &str) -> Result<Option<NEVec<Refusal>>, Box<dyn core::error::Error>> {
    match with_local(fields) {
        Ok(_) => Ok(None),
        Err(DocumentError::Rules(refusals)) => Ok(Some(refusals)),
        Err(DocumentError::Shape(source)) => Err(source.into()),
    }
}

#[rstest]
#[case::containers("containers", r#"{"id":"container:search","image":"<image>"}"#, Kind::Container)]
#[case::daemons("daemons", r#"{"id":"daemon:search","command":["search"]}"#, Kind::Daemon)]
fn one_identity_declared_twice_is_refused_by_its_kind_and_name(#[case] field: &str, #[case] row: &str, #[case] kind: Kind) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#"{{"{field}":[{row},{row}]}}"#);
    let want = Refusal::Duplicate { subject: Subject::Thing { kind, name: Name::try_new("search")? }, by: BTreeSet::from([Subject::Local]) };
    assert_eq!(broken(&fields)?, Some(nev![want]), "local: {fields}");
    Ok(())
}

#[test]
fn one_identity_declared_three_times_is_refused_once() -> Result<(), Box<dyn core::error::Error>> {
    let row = r#"{"id":"daemon:search","command":["search"]}"#;
    let fields = format!(r#"{{"daemons":[{row},{row},{row}]}}"#);
    let want = Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("search")? }, by: BTreeSet::from([Subject::Local]) };
    assert_eq!(broken(&fields)?, Some(nev![want]), "local: {fields}");
    Ok(())
}

#[test]
fn container_and_daemon_may_share_a_name() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:search","command":["search"]}]}"#;
    assert_eq!(broken(fields)?, None, "local: {fields}");
    Ok(())
}

#[rstest]
#[case::always("always", Restart::Always)]
#[case::on_failure("on-failure", Restart::OnFailure)]
fn ephemeral_container_that_restarts_is_refused_by_its_identity(#[case] word: &str, #[case] restart: Restart) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#"{{"containers":[{{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{{"restart":"{word}"}}}}]}}"#);
    let want = Refusal::Unhonored { subject: Subject::Thing { kind: Kind::Container, name: Name::try_new("scratch")? }, field: Field::Restart(restart), by: By::Ephemeral };
    assert_eq!(broken(&fields)?, Some(nev![want]), "DESIGN [112]: an ephemeral container never restarts: {fields}");
    Ok(())
}

#[rstest]
#[case::ephemeral_that_never_restarts(r#""ephemeral""#, r#"{"restart":"never"}"#)]
#[case::ephemeral_with_restart_unstated(r#""ephemeral""#, r#"{"start":"manual"}"#)]
#[case::stable_that_always_restarts(r#""stable""#, r#"{"restart":"always"}"#)]
#[case::expiring_that_always_restarts(r#"{"expiring":{"time":"2d"}}"#, r#"{"restart":"always"}"#)]
fn container_whose_lifetime_admits_its_restart_is_kept(#[case] lifetime: &str, #[case] keep: &str) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#"{{"containers":[{{"id":"container:scratch","image":"<image>","lifetime":{lifetime},"keep":{keep}}}]}}"#);
    assert_eq!(broken(&fields)?, None, "local: {fields}");
    Ok(())
}

#[test]
fn daemon_after_a_daemon_local_does_not_declare_is_refused_by_both() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net","daemon:vpn"]},{"id":"daemon:net","command":["net"]}]}"#;
    assert_eq!(
        broken(fields)?,
        Some(nev![Refusal::Unresolved {
            subject: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("sync")? },
            names: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("vpn")? },
            within: Box::new(Subject::Local),
        }]),
        "local: {fields}"
    );
    Ok(())
}

#[rstest]
#[case::after_itself_beside_one_after_none(r#"[{"id":"daemon:net","command":["net"]},{"id":"daemon:sync","command":["sync"],"after":["daemon:sync"]}]"#, &["sync"])]
#[case::after_each_other_with_one_after_them(
    r#"[{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:a"]},{"id":"daemon:d","command":["d"],"after":["daemon:a"]}]"#,
    &["a", "b"]
)]
#[case::around_a_ring_of_three(
    r#"[{"id":"daemon:c","command":["c"],"after":["daemon:a"]},{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]}]"#,
    &["a", "b", "c"]
)]
#[case::around_a_ring_of_four(
    r#"[{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]},
        {"id":"daemon:c","command":["c"],"after":["daemon:d"]},{"id":"daemon:d","command":["d"],"after":["daemon:a"]}]"#,
    &["a", "b", "c", "d"]
)]
#[case::through_the_second_daemon_it_starts_after(
    r#"[{"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:c"]},{"id":"daemon:b","command":["b"]},{"id":"daemon:c","command":["c"],"after":["daemon:a"]}]"#,
    &["a", "c"]
)]
#[case::through_the_second_daemon_one_on_the_way_starts_after(
    r#"[{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:c","daemon:d"]},
        {"id":"daemon:c","command":["c"]},{"id":"daemon:d","command":["d"],"after":["daemon:a"]}]"#,
    &["a", "b", "d"]
)]
fn daemon_that_starts_after_itself_through_after_is_refused(#[case] daemons: &str, #[case] cycle: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#"{{"daemons":{daemons}}}"#);
    let mut want = cycle.iter().map(|name| Name::try_new(*name).map(|name| Refusal::Cycle { daemon: Id { name } })).collect::<Result<Vec<_>, _>>()?;
    let mut got = broken(&fields)?.map_or_default(Vec::from);
    want.sort_by_cached_key(ToString::to_string);
    got.sort_by_cached_key(ToString::to_string);
    assert_eq!(got, want, "each daemon on the cycle, in any order, and none it leads to: local: {fields}");
    Ok(())
}

#[test]
fn daemons_after_one_daemon_by_two_paths_are_kept() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"daemons":[
        {"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:c"]},
        {"id":"daemon:b","command":["b"],"after":["daemon:d"]},
        {"id":"daemon:c","command":["c"],"after":["daemon:d"]},
        {"id":"daemon:d","command":["d"]}
    ]}"#;
    assert_eq!(broken(fields)?, None, "local: {fields}");
    Ok(())
}

/// Each rule is broken past the first row that could break it: a container restarts after another, two daemons are each stated twice, and each
/// of them starts after one `local` does not declare, from its first row alone.
#[test]
fn every_broken_rule_is_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{
        "containers":[{"id":"container:scratch","image":"<image>"},{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"always"}}],
        "daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]},{"id":"daemon:sync","command":["sync"]},
                   {"id":"daemon:net","command":["net"],"after":["daemon:dns"]},{"id":"daemon:net","command":["net"]}]
    }"#;
    let thing = |kind, name| Name::try_new(name).map(|name| Subject::Thing { kind, name });
    let (scratch, sync, net) = (thing(Kind::Container, "scratch")?, thing(Kind::Daemon, "sync")?, thing(Kind::Daemon, "net")?);
    let mut want = vec![
        Refusal::Duplicate { subject: scratch.clone(), by: BTreeSet::from([Subject::Local]) },
        Refusal::Unhonored { subject: scratch, field: Field::Restart(Restart::Always), by: By::Ephemeral },
        Refusal::Duplicate { subject: sync.clone(), by: BTreeSet::from([Subject::Local]) },
        Refusal::Duplicate { subject: net.clone(), by: BTreeSet::from([Subject::Local]) },
        Refusal::Unresolved { subject: sync, names: thing(Kind::Daemon, "vpn")?, within: Box::new(Subject::Local) },
        Refusal::Unresolved { subject: net, names: thing(Kind::Daemon, "dns")?, within: Box::new(Subject::Local) },
    ];
    let mut got = broken(fields)?.map_or_default(Vec::from);
    want.sort_by_cached_key(ToString::to_string);
    got.sort_by_cached_key(ToString::to_string);
    assert_eq!(got, want, "each rule broken, in any order: local: {fields}");
    Ok(())
}

#[test]
fn broken_rules_print_one_line_each() {
    let fields = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net","daemon:vpn"]}]}"#;
    let printed = with_local(fields).map_or_else(|error| error.to_string(), |_| String::new());
    let mut lines = printed.lines().collect::<Vec<_>>();
    lines.sort_unstable();
    assert_eq!(
        lines,
        ["`daemon:sync` names `daemon:net`, which `local` does not hold", "`daemon:sync` names `daemon:vpn`, which `local` does not hold"],
        "each refusal once, a line each, in any order: local: {fields}"
    );
}
