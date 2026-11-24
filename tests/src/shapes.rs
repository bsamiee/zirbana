//! Shapes of `local`: what a writer states for this computer decodes into the model unchanged, and what a document alone breaks is refused by its subject.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_document::{Binary, Container, Daemon, Docker, DockerStart, Document, DocumentError, Limits, Local, Logs, Schema, Scope, decoded};
use zirbana_resolver::{System, resolved};
use zirbana_types::{
    Attempts, By, Duration, ExecProbe, Field, Http, HttpPath, HttpProbe, Id, Keep, Kind, Lifetime, Name, Ready, Refusal, Renew, Restart, Rule, Signal, Size, Start, Stop, Subject, Supervisor, TcpProbe,
};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, Box<dyn core::error::Error>> { Ok(decoded(document.replace("<version>", ENGINE).as_bytes())?) }

#[test]
fn this_computer_with_docker_a_container_and_a_daemon_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("tools")?,
        apps: Vec::new(),
        local: Some(Local {
            docker: Some(Docker { cpus: NonZero::new(4), memory: Some(Size(const { NonZero::new(8 * 1024 * 1024 * 1024).unwrap() })), start: Some(DockerStart::Login) }),
            containers: vec![Container {
                id: Id { name: Name::try_new("scratch")? },
                image: "<image>".to_owned(),
                command: None,
                env: BTreeMap::new(),
                lifetime: Lifetime::Expiring { time: Duration::try_from(2.days())?, renew: Some(Renew::Activity) },
                keep: Keep::default(),
            }],
            daemons: vec![Daemon {
                id: Id { name: Name::try_new("sync")? },
                command: nev!["/opt/sync/sync".to_owned(), "--watch".to_owned()],
                binary: Binary::Present,
                scope: Scope::User,
                env: BTreeMap::new(),
                cwd: None,
                user: None,
                limits: Limits::default(),
                after: Vec::new(),
                logs: Logs::default(),
                keep: Keep { start: Some(Start::Login), restart: Some(Restart::OnFailure), ..Keep::default() },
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
        apps: Vec::new(),
        local: Some(Local {
            docker: None,
            containers: vec![Container {
                id: Id { name: Name::try_new("search")? },
                image: "<image>".to_owned(),
                command: None,
                env: BTreeMap::new(),
                lifetime: Lifetime::Stable,
                keep: Keep { restart: Some(Restart::Always), ready: Some(Ready::Http(HttpProbe { http: Http { port: None, path: HttpPath::try_new("/health")? }, within: None })), ..Keep::default() },
            }],
            daemons: vec![Daemon {
                id: Id { name: Name::try_new("exporter")? },
                command: nev!["exporter".to_owned()],
                binary: Binary::File("./bin/exporter".to_owned()),
                scope: Scope::User,
                env: BTreeMap::new(),
                cwd: None,
                user: None,
                limits: Limits::default(),
                after: Vec::new(),
                logs: Logs::default(),
                keep: Keep {
                    restart: Some(Restart::Always),
                    ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(9100), path: HttpPath::try_new("/metrics")? }, within: Some(Duration::try_from(30.seconds())?) })),
                    ..Keep::default()
                },
            }],
        }),
    };
    assert_eq!(golden(include_str!("../fixtures/kept/document.json"))?, want, "the rows of the second sketch of `SHAPE.md` section 03.4, under `local`");
    Ok(())
}

/// A document whose `local` holds these fields, decoded.
fn with_local(fields: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{fields}}}"#).as_bytes()) }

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
#[case::fraction_of_a_processor(r#"{"docker":{"cpus":1.5}}"#, "local.docker.cpus")]
#[case::container_without_image(r#"{"containers":[{"id":"container:search"}]}"#, "local.containers[0]")]
#[case::container_with_a_daemons_identity(r#"{"containers":[{"id":"daemon:search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_without_its_kind(r#"{"containers":[{"id":"search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_with_its_kind_capitalized(r#"{"containers":[{"id":"Container:search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::identity_with_a_refused_name(r#"{"containers":[{"id":"container:Search","image":"<image>"}]}"#, "local.containers[0].id")]
#[case::container_with_an_empty_command(r#"{"containers":[{"id":"container:search","image":"<image>","command":[]}]}"#, "local.containers[0].command")]
#[case::container_on_a_machine(r#"{"containers":[{"id":"container:search","image":"<image>","on":"machine:box"}]}"#, "local.containers[0].on")]
#[case::lifetime_outside_its_words(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":"forever"}]}"#, "local.containers[0].lifetime")]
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
#[case::scope_outside_its_words(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":"root"}]}"#, "local.daemons[0].scope")]
#[case::scope_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":{"system":null}}]}"#, "local.daemons[0].scope")]
#[case::binary_present_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"present":null}}]}"#, "local.daemons[0].binary.present")]
#[case::binary_file_as_a_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"file"}]}"#, "local.daemons[0].binary")]
#[case::binary_file_without_its_path(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"file":null}}]}"#, "local.daemons[0].binary.file")]
#[case::after_a_container(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["container:sync"]}]}"#, "local.daemons[0].after[0]")]
#[case::limit_it_does_not_hold(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"swap":"1GiB"}}]}"#, "local.daemons[0].limits.swap")]
#[case::no_open_files(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"files":0}}]}"#, "local.daemons[0].limits.files")]
#[case::logs_of_no_size(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"max":"0 MB"}}]}"#, "local.daemons[0].logs.max")]
#[case::docker_as_a_list(r#"{"docker":[4,null,null]}"#, "local.docker")]
#[case::container_as_a_list(r#"{"containers":[["container:search","<image>",null,{},null,null]]}"#, "local.containers[0]")]
#[case::keep_of_a_container_as_a_list(r#"{"containers":[{"id":"container:search","image":"<image>","keep":[null,"always",null,null,null]}]}"#, "local.containers[0].keep")]
#[case::daemon_as_a_list(r#"{"daemons":[["daemon:sync",["sync"],null,null,{},null,null,null,[],null,null]]}"#, "local.daemons[0]")]
#[case::limits_as_a_list(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":[null,2,null]}]}"#, "local.daemons[0].limits")]
#[case::logs_as_a_list(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":[null]}]}"#, "local.daemons[0].logs")]
#[case::lifetime_of_null(r#"{"containers":[{"id":"container:search","image":"<image>","lifetime":null}]}"#, "local.containers[0].lifetime")]
#[case::binary_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":null}]}"#, "local.daemons[0].binary")]
#[case::scope_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":null}]}"#, "local.daemons[0].scope")]
#[case::limits_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":null}]}"#, "local.daemons[0].limits")]
#[case::logs_of_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":null}]}"#, "local.daemons[0].logs")]
#[case::keep_of_a_container_of_null(r#"{"containers":[{"id":"container:search","image":"<image>","keep":null}]}"#, "local.containers[0].keep")]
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
#[case::attempts_outside_its_words(r#"{"attempts":"infinite"}"#, "local.daemons[0].keep.attempts")]
#[case::ready_outside_its_words(r#"{"ready":"started"}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_two_probes(r#"{"ready":{"http":"/health","tcp":9100}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_no_probe(r#"{"ready":{"within":"30s"}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_no_probe_and_no_fields(r#"{"ready":{}}"#, "local.daemons[0].keep.ready")]
#[case::tcp_on_no_port(r#"{"ready":{"tcp":0}}"#, "local.daemons[0].keep.ready.tcp")]
#[case::exec_of_no_command(r#"{"ready":{"exec":[]}}"#, "local.daemons[0].keep.ready.exec")]
#[case::probe_with_a_refused_within(r#"{"ready":{"http":"/health","within":"0s"}}"#, "local.daemons[0].keep.ready.within")]
#[case::probe_with_a_field_it_does_not_hold(r#"{"ready":{"http":"/health","port":9100}}"#, "local.daemons[0].keep.ready.port")]
#[case::signal_with_its_prefix(r#"{"stop":{"signal":"SIGTERM"}}"#, "local.daemons[0].keep.stop.signal")]
#[case::signal_in_lowercase(r#"{"stop":{"signal":"term"}}"#, "local.daemons[0].keep.stop.signal")]
#[case::field_keep_does_not_hold(r#"{"backoff":"10s"}"#, "local.daemons[0].keep.backoff")]
#[case::keep_as_a_list(r#"[null,"always",null,null,null]"#, "local.daemons[0].keep")]
#[case::stop_as_a_list(r#"{"stop":["INT","30s"]}"#, "local.daemons[0].keep.stop")]
#[case::attempts_of_null(r#"{"attempts":null}"#, "local.daemons[0].keep.attempts")]
#[case::stop_of_null(r#"{"stop":null}"#, "local.daemons[0].keep.stop")]
#[case::stop_time_of_null(r#"{"stop":{"within":null}}"#, "local.daemons[0].keep.stop.within")]
fn refused_keep_field_is_named_by_its_path(#[case] keep: &str, #[case] path: &str) {
    assert_eq!(kept(keep), Err(path.to_owned()), "keep: {keep}");
}

#[rstest]
#[case::unlimited_attempts(r#"{"attempts":"unlimited"}"#, Keep { attempts: Attempts::Unlimited, ..Keep::default() })]
#[case::count_of_attempts(r#"{"attempts":3}"#, Keep { attempts: Attempts::Count(const { NonZero::new(3).unwrap() }), ..Keep::default() })]
#[case::ready_on_notice(r#"{"ready":"notify"}"#, Keep { ready: Some(Ready::Notify), ..Keep::default() })]
#[case::ready_on_a_port(r#"{"ready":{"tcp":5432}}"#, Keep { ready: Some(Ready::Tcp(TcpProbe { tcp: const { NonZero::new(5432).unwrap() }, within: None })), ..Keep::default() })]
#[case::ready_on_a_command(
    r#"{"ready":{"exec":["pg_isready","-q"]}}"#,
    Keep { ready: Some(Ready::Exec(ExecProbe { exec: nev!["pg_isready".to_owned(), "-q".to_owned()], within: None })), ..Keep::default() }
)]
#[case::stop_by_signal(r#"{"stop":{"signal":"INT"}}"#, Keep { stop: Stop { signal: Some(Signal::Int), ..Stop::default() }, ..Keep::default() })]
#[case::every_start_word(r#"{"start":"manual","restart":"never"}"#, Keep { start: Some(Start::Manual), restart: Some(Restart::Never), ..Keep::default() })]
fn stated_keep_decodes_as_written(#[case] keep: &str, #[case] want: Keep) {
    assert_eq!(kept(keep), Ok(Some(want)), "keep: {keep}");
}

#[rstest]
#[case::seconds("30s", 30.seconds())]
#[case::days("2d", 2.days())]
#[case::words("2 days", 2.days())]
#[case::weeks("1w", 1.week())]
#[case::units_together("1h 30m", 1.hour().minutes(30))]
#[case::fraction_of_the_smallest_unit("1.5s", 1.second().milliseconds(500))]
#[case::iso_8601("PT30S", 30.seconds())]
fn time_reads_as_jiff_reads_it(#[case] text: &str, #[case] want: jiff::Span) -> Result<(), Box<dyn core::error::Error>> {
    let within = kept(&format!(r#"{{"stop":{{"within":"{text}"}}}}"#))?.map(|keep| keep.stop.within);
    assert_eq!(within, Some(Duration::try_from(want)?), "within: {text}");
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

#[test]
fn day_counts_twenty_four_hours() -> Result<(), Refusal> {
    assert_eq!(Duration::try_from(2.days())?, Duration::try_from(48.hours())?, "decision [220]: a day counts 24 hours");
    Ok(())
}

#[rstest]
#[case::zero(0.seconds(), "0s")]
#[case::months(1.month(), "1mo")]
#[case::years(2.years(), "2y")]
fn time_refused_is_named_as_written(#[case] span: jiff::Span, #[case] written: &str) {
    assert_eq!(Duration::try_from(span), Err(Refusal::Value { rule: Rule::Duration, found: written.to_owned() }), "time: {written}");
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
fn size_reads_as_bytesize_reads_it(#[case] text: &str, #[case] bytes: u64) -> Result<(), Box<dyn core::error::Error>> {
    let memory = fault(&format!(r#"{{"docker":{{"memory":"{text}"}}}}"#))?.local.and_then(|local| local.docker).and_then(|docker| docker.memory);
    assert_eq!(memory, Some(Size(NonZero::new(bytes).ok_or("each case holds bytes above zero")?)), "memory: {text}");
    Ok(())
}

#[rstest]
#[case::zero_bytes("0")]
#[case::zero_of_a_unit("0 GiB")]
#[case::unit_bytesize_does_not_know("8 GiBs")]
#[case::unit_alone("GiB")]
#[case::negative("-1GiB")]
#[case::space_before("  8GiB")]
#[case::space_after("8GiB ")]
#[case::comma_as_the_decimal_mark("1,5GiB")]
fn size_outside_the_grammar_or_not_above_zero_is_refused(#[case] text: &str) {
    assert_eq!(fault(&format!(r#"{{"docker":{{"memory":"{text}"}}}}"#)).map(|_| ()), Err("local.docker.memory".to_owned()), "memory: {text}");
}

#[rstest]
#[case::zero_of_a_unit("0 GiB")]
#[case::less_than_a_byte("0.5 B")]
#[case::past_the_largest_count_of_bytes("18446744073709551616 B")]
#[case::past_the_largest_count_in_a_unit("100 EiB")]
#[case::past_the_largest_count_in_a_fraction("16.5 EiB")]
fn size_refused_is_named_as_written(#[case] text: &str) {
    assert_eq!(text.parse::<Size>(), Err(Refusal::Value { rule: Rule::Size, found: text.to_owned() }), "memory: {text}");
}

#[rstest]
#[case::path_alone("/health", None, "/health")]
#[case::port_and_path(":9100/metrics", Some(9100), "/metrics")]
#[case::highest_port_and_root(":65535/", Some(65_535), "/")]
#[case::path_with_a_query("/health?full=1", None, "/health?full=1")]
fn http_probe_reads_as_a_path_with_an_optional_port(#[case] text: &str, #[case] port: Option<u16>, #[case] path: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = Http { port: port.and_then(NonZero::new), path: HttpPath::try_new(path)? };
    assert_eq!(kept(&format!(r#"{{"ready":{{"http":"{text}"}}}}"#))?, Some(Keep { ready: Some(Ready::Http(HttpProbe { http: want, within: None })), ..Keep::default() }), "http: {text}");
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
         "limits":{"memory":"1GiB","cpus":2,"files":4096},"after":["daemon:net"],"logs":{"max":"70 MB"},"keep":{"start":"boot"}},
        {"id":"daemon:net","command":["net"]}
    ]}"#;
    let want = Daemon {
        id: Id { name: Name::try_new("sync")? },
        command: nev!["sync".to_owned()],
        binary: Binary::Present,
        scope: Scope::System,
        env: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        cwd: Some("/srv/sync".to_owned()),
        user: Some("sync".to_owned()),
        limits: Limits { memory: Some(Size(const { NonZero::new(1024 * 1024 * 1024).unwrap() })), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: vec![Id { name: Name::try_new("net")? }],
        logs: Logs { max: Size(const { NonZero::new(70_000_000).unwrap() }) },
        keep: Keep { start: Some(Start::Boot), ..Keep::default() },
    };
    assert_eq!(fault(fields)?.local.and_then(|local| local.daemons.into_iter().next()), Some(want), "local: {fields}");
    Ok(())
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
    let want = Refusal::Repeated { subject: Subject::Thing { kind, name: Name::try_new("search")? }, by: BTreeSet::from([Subject::Local]) };
    assert_eq!(broken(&fields)?, Some(nev![want]), "local: {fields}");
    Ok(())
}

#[test]
fn one_identity_declared_three_times_is_refused_once() -> Result<(), Box<dyn core::error::Error>> {
    let row = r#"{"id":"daemon:search","command":["search"]}"#;
    let fields = format!(r#"{{"daemons":[{row},{row},{row}]}}"#);
    let want = Refusal::Repeated { subject: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("search")? }, by: BTreeSet::from([Subject::Local]) };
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

#[rstest]
#[case::on_a_mac(System::Mac, Supervisor::Launchd)]
#[case::on_linux(System::Linux, Supervisor::Systemd)]
fn daemon_naming_a_user_under_a_stated_user_scope_is_refused_once_where_it_resolves(#[case] system: System, #[case] supervisor: Supervisor) -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":"user","user":"backup"}]}"#;
    let want = Refusal::Unhonored { subject: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("sync")? }, field: Field::User, by: By::Supervisor(supervisor) };
    assert_eq!(resolved(&with_local(fields)?, system), Err(nev![want]), "DESIGN 08.3[06]: `user` is refused under user scope, stated or by default: {fields}");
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

#[test]
fn daemon_after_one_undeclared_daemon_twice_is_refused_once() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn","daemon:vpn"]}]}"#;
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
#[case::after_itself(r#"[{"id":"daemon:sync","command":["sync"],"after":["daemon:sync"]}]"#, &["sync"])]
#[case::after_each_other_with_one_after_them(
    r#"[{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:a"]},{"id":"daemon:d","command":["d"],"after":["daemon:a"]}]"#,
    &["a", "b"]
)]
#[case::around_a_ring_of_three(
    r#"[{"id":"daemon:c","command":["c"],"after":["daemon:a"]},{"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:c"]}]"#,
    &["a", "b", "c"]
)]
fn daemon_that_starts_after_itself_through_after_is_refused(#[case] daemons: &str, #[case] cycle: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let fields = format!(r#"{{"daemons":{daemons}}}"#);
    let want = cycle.iter().map(|name| Name::try_new(*name).map(|name| Refusal::Cycle { daemon: Id { name } })).collect::<Result<Vec<_>, _>>()?;
    let got = broken(&fields)?.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "each daemon on the cycle, in any order, and none it leads to: got {got:?}, local: {fields}");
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

#[test]
fn every_broken_rule_is_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let fields = r#"{
        "containers":[{"id":"container:scratch","image":"<image>","lifetime":"ephemeral","keep":{"restart":"always"}},{"id":"container:scratch","image":"<image>"}],
        "daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]}]
    }"#;
    let (scratch, sync) = (Subject::Thing { kind: Kind::Container, name: Name::try_new("scratch")? }, Subject::Thing { kind: Kind::Daemon, name: Name::try_new("sync")? });
    let want = [
        Refusal::Repeated { subject: scratch.clone(), by: BTreeSet::from([Subject::Local]) },
        Refusal::Unhonored { subject: scratch, field: Field::Restart(Restart::Always), by: By::Ephemeral },
        Refusal::Unresolved { subject: sync, names: Subject::Thing { kind: Kind::Daemon, name: Name::try_new("vpn")? }, within: Box::new(Subject::Local) },
    ];
    let got = broken(fields)?.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "each rule broken, in any order: got {got:?}");
    Ok(())
}

#[test]
fn broken_rules_print_one_line_each() {
    let fields = r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net","daemon:vpn"]}]}"#;
    let printed = with_local(fields).map(|_| ()).map_err(|error| error.to_string());
    let want = "`daemon:sync` names `daemon:net`, which `local` does not hold\n`daemon:sync` names `daemon:vpn`, which `local` does not hold";
    assert_eq!(printed, Err(want.to_owned()), "local: {fields}");
}
