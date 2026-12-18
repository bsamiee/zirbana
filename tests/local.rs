use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{nebts, nev};
use oci_spec::distribution::Reference;
use rstest::rstest;
use zirbana_document::{
    Attempts, Binary, By, CommandLine, Container, Daemon, Docker, DockerStart, DocumentError, Field, Id, Keep, Kind, Lifetime, Limits, Local, Logs, Name, Probe, Program, Ready, Refusal, Restart,
    Rule, Scope, Signal, Size, Start, Stop, Subject,
};

use crate::document::{assert_refusals, assert_refused_at, checked, decode, directory, thing};

fn with_local(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"tools","local":{fields}}}"#) }

fn with_keep(keep: &str) -> String { with_local(&format!(r#"{{"daemons":[{{"id":"daemon:sync","command":["sync"],"keep":{keep}}}]}}"#)) }

#[rstest]
#[case::every_field_stated(
    r#"{"docker":{"cpus":2,"memory":"18446744073709551615 B","start":"login"},
        "containers":[{"id":"container:search","image":"getmeili/meilisearch:v1.13","command":["serve","--port","8080"],"env":{"MODE":"a"},"lifetime":"ephemeral",
                       "keep":{"start":"manual","restart":"never","attempts":"unlimited","ready":{"tcp":8080},"stop":{"signal":"QUIT","within":"1m"}},
                       "port":8080,"logs":{"maxSize":"20 MB","maxFiles":3}}],
        "daemons":[{"id":"daemon:sync","command":["sync","--watch"],"binary":{"file":"./bin/sync"},"scope":"system","env":{"PATH":"/opt/bin","_LOG9":"x"},"cwd":"/srv/sync",
                    "user":"_sync","limits":{"memory":"1GiB","cpus":2,"files":4096},"after":["daemon:net"],"logs":{"maxSize":"70 MB"},
                    "keep":{"start":"boot","restart":"always","attempts":3,"ready":"notify"}},
                   {"id":"daemon:net","command":["/usr/sbin/net"]}]}"#,
    || Ok(Local {
        docker: Docker { cpus: Some(const { NonZero::new(2).unwrap() }), memory: Some(Size(NonZero::<u64>::MAX)), start: Some(DockerStart::Login) },
        containers: vec![Container {
            id: Id::try_from(Name::try_new("search")?)?,
            image: Reference::with_tag("docker.io".to_owned(), "getmeili/meilisearch".to_owned(), "v1.13".to_owned()),
            command: Some(nev!["serve".to_owned(), "--port".to_owned(), "8080".to_owned()]),
            env: BTreeMap::from([("MODE".parse()?, "a".to_owned())]),
            lifetime: Lifetime::Ephemeral,
            keep: Keep {
                start: Some(Start::Manual),
                restart: Some(Restart::Never),
                attempts: Attempts::Unlimited,
                ready: Some(Ready::Probe { probe: Probe::Tcp(const { NonZero::new(8080).unwrap() }), within: "60s".parse()? }),
                stop: Stop { signal: Some(Signal::Quit), within: "60s".parse()? },
            },
            port: Some(const { NonZero::new(8080).unwrap() }),
            logs: Logs { max_size: Size(const { NonZero::new(20_000_000).unwrap() }), max_files: const { NonZero::new(3).unwrap() } },
            on: (),
        }],
        daemons: vec![
            Daemon {
                id: Id::try_from(Name::try_new("sync")?)?,
                command: CommandLine { program: "sync".parse::<Program>()?, arguments: vec!["--watch".to_owned()] },
                binary: Binary::File("./bin/sync".to_owned()),
                scope: Some(Scope::System),
                env: BTreeMap::from([("PATH".parse()?, "/opt/bin".to_owned()), ("_LOG9".parse()?, "x".to_owned())]),
                cwd: directory("/srv/sync")?,
                user: Some("_sync".parse()?),
                limits: Limits { memory: Some(Size(const { NonZero::new(1 << 30).unwrap() })), cpus: Some(const { NonZero::new(2).unwrap() }), files: Some(const { NonZero::new(4096).unwrap() }) },
                after: BTreeSet::from([Id::try_from(Name::try_new("net")?)?]),
                logs: Some(Logs { max_size: Size(const { NonZero::new(70_000_000).unwrap() }), .. }),
                keep: Keep {
                    start: Some(Start::Boot),
                    restart: Some(Restart::Always),
                    attempts: Attempts::Count(const { NonZero::new(3).unwrap() }),
                    ready: Some(Ready::Notify),
                    stop: Stop { signal: None, within: "10s".parse()? },
                },
                on: (),
            },
            Daemon {
                id: Id::try_from(Name::try_new("net")?)?,
                command: CommandLine { program: "/usr/sbin/net".parse::<Program>()?, arguments: Vec::new() },
                scope: None,
                keep: Keep::default(),
                on: (),
                ..
            },
        ],
    })
)]
#[case::every_field_left_out(
    r#"{"containers":[{"id":"container:search","image":"busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6"}],"daemons":[{"id":"daemon:sync","command":["sync"]}]}"#,
    || Ok(Local {
        docker: Docker { cpus: None, memory: None, start: None },
        containers: vec![Container {
            id: Id::try_from(Name::try_new("search")?)?,
            image: Reference::with_digest(
                "docker.io".to_owned(),
                "library/busybox".to_owned(),
                "sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6".to_owned(),
            ),
            command: None,
            env: BTreeMap::new(),
            lifetime: Lifetime::Stable,
            keep: Keep { start: None, restart: None, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: "10s".parse()? } },
            port: None,
            logs: Logs { max_size: Size(const { NonZero::new(50_000_000).unwrap() }), max_files: NonZero::MIN },
            on: (),
        }],
        daemons: vec![Daemon {
            id: Id::try_from(Name::try_new("sync")?)?,
            command: CommandLine { program: "sync".parse::<Program>()?, arguments: Vec::new() },
            binary: Binary::Present,
            scope: None,
            env: BTreeMap::new(),
            cwd: None,
            user: None,
            limits: Limits { memory: None, cpus: None, files: None },
            after: BTreeSet::new(),
            logs: None,
            keep: Keep { start: None, restart: None, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: "10s".parse()? } },
            on: (),
        }],
    })
)]
fn local_decodes_each_field_as_written_and_each_left_out_as_its_default(#[case] fields: &str, #[case] want: fn() -> Result<Local, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    assert_eq!(decode(&with_local(fields))?.local, want()?, "local: {fields}");
    Ok(())
}

#[rstest]
#[case::field_local_does_not_hold(r#"{"machines":[]}"#, "local.machines")]
#[case::docker_as_a_list(r#"{"docker":[4,null,null]}"#, "local.docker")]
#[case::docker_field_it_does_not_hold(r#"{"docker":{"mounts":[]}}"#, "local.docker.mounts")]
#[case::docker_start_outside_its_words(r#"{"docker":{"start":"always"}}"#, "local.docker.start")]
#[case::docker_start_as_a_tagged_word(r#"{"docker":{"start":{"login":null}}}"#, "local.docker.start.login")]
#[case::memory_of_no_bytes(r#"{"docker":{"memory":"0"}}"#, "local.docker.memory")]
#[case::memory_past_the_largest_count_in_a_unit(r#"{"docker":{"memory":"100 EiB"}}"#, "local.docker.memory")]
#[case::memory_past_the_largest_count_in_a_fraction(r#"{"docker":{"memory":"16.5 EiB"}}"#, "local.docker.memory")]
#[case::container_as_a_list(r#"{"containers":[["container:search","busybox:1.37.0"]]}"#, "local.containers[0]")]
#[case::container_image_that_is_no_reference(r#"{"containers":[{"id":"container:search","image":"Search:1"}]}"#, "local.containers[0].image")]
#[case::container_field_it_does_not_hold(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","restart":"always"}]}"#, "local.containers[0].restart")]
#[case::container_variable_twice(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","env":{"MODE":"a","MODE":"b"}}]}"#, "local.containers[0].env")]
#[case::container_variable_of_no_name(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","env":{"":"a"}}]}"#, "local.containers[0].env.")]
#[case::container_variable_holding_an_equals_sign(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","env":{"MODE=x":"a"}}]}"#, "local.containers[0].env.MODE=x")]
#[case::container_variable_holding_a_nul(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","env":{"MO\u0000DE":"a"}}]}"#, "local.containers[0].env.MO\0DE")]
#[case::container_value_holding_a_nul(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","env":{"MODE":"a\u0000b"}}]}"#, "local.containers[0].env.MODE")]
#[case::container_argument_holding_a_nul(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","command":["serve","a\u0000b"]}]}"#, "local.containers[0].command[1]")]
#[case::lifetime_outside_its_words(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","lifetime":"forever"}]}"#, "local.containers[0].lifetime")]
#[case::ephemeral_as_a_tagged_word(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","lifetime":{"ephemeral":null}}]}"#, "local.containers[0].lifetime.ephemeral")]
#[case::expiring_as_a_list(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","lifetime":{"expiring":["2d","activity"]}}]}"#, "local.containers[0].lifetime.expiring")]
#[case::renew_as_a_tagged_word(
    r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","lifetime":{"expiring":{"time":"2d","renew":{"activity":null}}}}]}"#,
    "local.containers[0].lifetime.expiring.renew.activity"
)]
#[case::container_logs_field_it_does_not_hold(r#"{"containers":[{"id":"container:search","image":"busybox:1.37.0","logs":{"compress":true}}]}"#, "local.containers[0].logs.compress")]
#[case::daemon_with_a_lifetime(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"lifetime":"stable"}]}"#, "local.daemons[0].lifetime")]
#[case::command_as_text(r#"{"daemons":[{"id":"daemon:sync","command":"sync"}]}"#, "local.daemons[0].command")]
#[case::command_of_no_program(r#"{"daemons":[{"id":"daemon:sync","command":[]}]}"#, "local.daemons[0].command")]
#[case::program_a_supervisor_refuses(r#"{"daemons":[{"id":"daemon:sync","command":["bin/sync","a"]}]}"#, "local.daemons[0].command[0]")]
#[case::argument_that_is_no_text(r#"{"daemons":[{"id":"daemon:sync","command":["sync",5]}]}"#, "local.daemons[0].command[1]")]
#[case::argument_holding_a_nul(r#"{"daemons":[{"id":"daemon:sync","command":["sync","a\u0000b"]}]}"#, "local.daemons[0].command[1]")]
#[case::variable_after_a_digit(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"env":{"1LOG":"a"}}]}"#, "local.daemons[0].env.1LOG")]
#[case::variable_holding_a_dash(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"env":{"LOG-LEVEL":"a"}}]}"#, "local.daemons[0].env.LOG-LEVEL")]
#[case::value_holding_a_nul(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"env":{"LOG":"a\u0000b"}}]}"#, "local.daemons[0].env.LOG")]
#[case::binary_outside_its_words(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"absent"}]}"#, "local.daemons[0].binary")]
#[case::binary_file_as_a_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":"file"}]}"#, "local.daemons[0].binary.file")]
#[case::binary_present_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"present":null}}]}"#, "local.daemons[0].binary.present")]
#[case::binary_of_no_form(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{}}]}"#, "local.daemons[0].binary")]
#[case::binary_file_holding_a_nul(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"file":"./bin/sy\u0000nc"}}]}"#, "local.daemons[0].binary.file")]
#[case::binary_file_beside_another_key(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"binary":{"file":"./sync","mode":"0755"}}]}"#, "local.daemons[0].binary")]
#[case::scope_as_a_tagged_word(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"scope":{"system":null}}]}"#, "local.daemons[0].scope.system")]
#[case::after_one_daemon_twice(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn","daemon:vpn"]}]}"#, "local.daemons[0].after")]
#[case::cwd_of_no_text(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"cwd":""}]}"#, "local.daemons[0].cwd")]
#[case::cwd_from_a_folder_inside(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"cwd":"srv/sync"}]}"#, "local.daemons[0].cwd")]
#[case::cwd_through_a_parent(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"cwd":"/srv/../sync"}]}"#, "local.daemons[0].cwd")]
#[case::cwd_ending_in_a_space(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"cwd":"/srv/sync "}]}"#, "local.daemons[0].cwd")]
#[case::cwd_holding_a_nul(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"cwd":"/srv/a\u0000b"}]}"#, "local.daemons[0].cwd")]
#[case::user_of_no_name(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":""}]}"#, "local.daemons[0].user")]
#[case::user_after_a_space(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":" sync"}]}"#, "local.daemons[0].user")]
#[case::user_before_a_space(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"sync "}]}"#, "local.daemons[0].user")]
#[case::user_holding_a_tab(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"sy\tnc"}]}"#, "local.daemons[0].user")]
#[case::user_holding_a_colon(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"sy:nc"}]}"#, "local.daemons[0].user")]
#[case::user_holding_a_slash(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"sy/nc"}]}"#, "local.daemons[0].user")]
#[case::user_of_digits(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"1001"}]}"#, "local.daemons[0].user")]
#[case::user_of_a_dash_and_digits(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":"-1"}]}"#, "local.daemons[0].user")]
#[case::user_of_two_dots(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"user":".."}]}"#, "local.daemons[0].user")]
#[case::limit_it_does_not_hold(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"swap":"1GiB"}}]}"#, "local.daemons[0].limits.swap")]
#[case::daemon_logs_by_a_name_of_no_field(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"max":"70 MB"}}]}"#, "local.daemons[0].logs.max")]
#[case::daemon_logs_null(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":null}]}"#, "local.daemons[0].logs")]
#[case::no_active_log(r#"{"daemons":[{"id":"daemon:sync","command":["sync"],"logs":{"maxFiles":0}}]}"#, "local.daemons[0].logs.maxFiles")]
fn refused_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) { assert_refused_at(&with_local(fields), decode, path, "local"); }

#[rstest]
#[case::keep_as_a_list(r#"[null,"always","unlimited",null,{}]"#, "local.daemons[0].keep")]
#[case::field_keep_does_not_hold(r#"{"backoff":"10s"}"#, "local.daemons[0].keep.backoff")]
#[case::start_as_a_tagged_word(r#"{"start":{"boot":null}}"#, "local.daemons[0].keep.start.boot")]
#[case::restart_as_a_tagged_word(r#"{"restart":{"always":null}}"#, "local.daemons[0].keep.restart.always")]
#[case::no_attempts(r#"{"attempts":0}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_past_the_most(r#"{"attempts":4294967296}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_outside_its_words(r#"{"attempts":"infinite"}"#, "local.daemons[0].keep.attempts")]
#[case::attempts_as_a_tagged_word(r#"{"attempts":{"unlimited":null}}"#, "local.daemons[0].keep.attempts")]
#[case::ready_outside_its_words(r#"{"ready":"started"}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_two_probes(r#"{"ready":{"http":"/health","tcp":9100}}"#, "local.daemons[0].keep.ready")]
#[case::ready_with_no_probe(r#"{"ready":{"within":"30s"}}"#, "local.daemons[0].keep.ready")]
#[case::http_of_null_beside_tcp(r#"{"ready":{"http":null,"tcp":5432}}"#, "local.daemons[0].keep.ready.http")]
#[case::probe_with_a_field_it_does_not_hold(r#"{"ready":{"http":"/health","port":9100}}"#, "local.daemons[0].keep.ready.port")]
#[case::http_port_with_a_sign(r#"{"ready":{"http":":+9100/health"}}"#, "local.daemons[0].keep.ready.http")]
#[case::http_port_without_a_path(r#"{"ready":{"http":":9100"}}"#, "local.daemons[0].keep.ready.http")]
#[case::http_colon_without_a_port(r#"{"ready":{"http":":/health"}}"#, "local.daemons[0].keep.ready.http")]
#[case::http_path_without_a_slash(r#"{"ready":{"http":"health"}}"#, "local.daemons[0].keep.ready.http")]
#[case::http_path_with_a_space(r#"{"ready":{"http":"/he alth"}}"#, "local.daemons[0].keep.ready.http")]
#[case::stop_as_a_list(r#"{"stop":["INT","30s"]}"#, "local.daemons[0].keep.stop")]
#[case::signal_as_a_tagged_word(r#"{"stop":{"signal":{"TERM":null}}}"#, "local.daemons[0].keep.stop.signal.TERM")]
#[case::signal_with_its_prefix(r#"{"stop":{"signal":"SIGTERM"}}"#, "local.daemons[0].keep.stop.signal")]
#[case::time_of_zero(r#"{"stop":{"within":"0s"}}"#, "local.daemons[0].keep.stop.within")]
#[case::time_below_zero(r#"{"stop":{"within":"-30s"}}"#, "local.daemons[0].keep.stop.within")]
#[case::time_outside_the_grammar(r#"{"stop":{"within":"soon"}}"#, "local.daemons[0].keep.stop.within")]
#[case::time_finer_than_a_microsecond(r#"{"stop":{"within":"1s 1ns"}}"#, "local.daemons[0].keep.stop.within")]
#[case::exec_word_holding_a_nul(r#"{"ready":{"exec":["check","a\u0000b"]}}"#, "local.daemons[0].keep.ready.exec[1]")]
fn refused_keep_field_is_named_by_its_path(#[case] keep: &str, #[case] path: &str) { assert_refused_at(&with_keep(keep), decode, path, "keep"); }

#[rstest]
#[case::path_from_a_folder_inside("bin/sync")]
#[case::path_from_its_own_folder("./sync")]
#[case::no_text("")]
#[case::root("/")]
#[case::path_to_a_folder("/opt/sync/")]
#[case::path_ending_in_a_dot("/opt/.")]
#[case::path_ending_in_two_dots("/opt/..")]
#[case::name_of_a_dot(".")]
#[case::name_of_two_dots("..")]
#[case::name_of_a_semicolon(";")]
#[case::name_after_a_dash("-sync")]
#[case::name_after_an_at("@sync")]
#[case::name_after_a_colon(":sync")]
#[case::name_after_a_bar("|sync")]
#[case::name_after_a_plus("+sync")]
#[case::name_after_a_bang("!sync")]
#[case::line_break("/opt/sy\nnc")]
#[case::tab("sy\tnc")]
#[case::nul("sy\0nc")]
#[case::delete("sy\u{7f}nc")]
#[case::double_quote("sy\"nc")]
#[case::single_quote("/opt/sy'nc")]
#[case::backslash("sy\\nc")]
#[case::star("/opt/sy*")]
#[case::question_mark("sy?nc")]
#[case::bracket("sy[n]c")]
#[case::name_of_256_bytes("a".repeat(256))]
#[case::path_with_a_name_of_256_bytes(format!("/opt/{}", "a".repeat(256)))]
#[case::path_of_1024_bytes(format!("/{0}/{0}/{0}/{1}", "a".repeat(255), "a".repeat(255)))]
fn program_a_supervisor_refuses_is_refused_as_written(#[case] text: String) {
    assert_eq!(text.parse::<Program>(), Err(Refusal::Value { rule: Rule::Program, found: text.clone() }), "program {text:?}");
}

#[rstest]
#[case::name_of_255_bytes("a".repeat(255), |program: &Program| matches!(program, Program::Bare(_)))]
#[case::name_with_a_space_a_percent_a_dollar_and_inner_marks("my sync%$x-y@z", |program: &Program| matches!(program, Program::Bare(_)))]
#[case::name_holding_a_c1_control("sy\u{85}nc", |program: &Program| matches!(program, Program::Bare(_)))]
#[case::path_of_1023_bytes(format!("/{0}/{0}/{0}/{1}", "a".repeat(255), "a".repeat(254)), |program: &Program| matches!(program, Program::Absolute(_)))]
#[case::path_through_a_parent_to_a_name_after_a_dash("/opt/my app/../bin/-sync", |program: &Program| matches!(program, Program::Absolute(_)))]
fn program_within_every_limit_decodes_to_its_form(#[case] text: String, #[case] form: fn(&Program) -> bool) -> Result<(), Refusal> {
    let program = text.parse::<Program>()?;
    assert_eq!((form(&program), program.as_ref()), (true, text.as_str()), "program {text:?}");
    Ok(())
}

#[rstest]
#[case::whole_second("1s", 1)]
#[case::a_microsecond_past_a_second("1s 1us", 2)]
#[case::a_microsecond_short_of_a_second("999999us", 1)]
#[case::largest("1043497w 7304484d 175307616h 10518456960m 631107417600s 631107417600000ms 631107417600000000us 9223372036854775000ns", 4_426_974_863_237)]
fn stop_time_counts_whole_seconds_rounded_up(#[case] text: &str, #[case] want: i64) -> Result<(), DocumentError> {
    let daemon = decode(&with_keep(&format!(r#"{{"stop":{{"within":"{text}"}}}}"#)))?.local.daemons.into_iter().next();
    assert_eq!(daemon.map(|daemon| daemon.keep.stop.within.seconds()), Some(want), "within: {text}");
    Ok(())
}

#[rstest]
#[case::every_rule_broken(
    r#"{"containers":[{"id":"container:scratch","image":"busybox:1.37.0"},{"id":"container:scratch","image":"busybox:1.37.0","lifetime":"ephemeral","keep":{"restart":"always"}}],
        "daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]},{"id":"daemon:sync","command":["sync"]},
                   {"id":"daemon:exporter","command":["exporter"],"binary":{"file":"./bin/export"}},
                   {"id":"daemon:a","command":["a"],"after":["daemon:b"]},{"id":"daemon:b","command":["b"],"after":["daemon:a"]}]}"#,
    || Ok(vec![
        Refusal::Duplicate { subject: thing(Kind::Container, "scratch")?, by: nebts![Subject::Local] },
        Refusal::Unhonored { subject: Box::new(thing(Kind::Container, "scratch")?), field: Field::Restart, by: By::Ephemeral, within: Box::new(Subject::Local) },
        Refusal::Duplicate { subject: thing(Kind::Daemon, "sync")?, by: nebts![Subject::Local] },
        Refusal::Unresolved { subject: thing(Kind::Daemon, "sync")?, names: thing(Kind::Daemon, "vpn")?, within: Box::new(Subject::Local) },
        Refusal::Unhonored { subject: Box::new(thing(Kind::Daemon, "exporter")?), field: Field::Program("exporter".to_owned()), by: By::Upload, within: Box::new(Subject::Local) },
        Refusal::Cycle { daemon: Id::try_from(Name::try_new("a")?)?, within: Box::new(Subject::Local) },
        Refusal::Cycle { daemon: Id::try_from(Name::try_new("b")?)?, within: Box::new(Subject::Local) },
    ])
)]
#[case::each_rule_met_at_its_nearest(
    r#"{"containers":[{"id":"container:never","image":"busybox:1.37.0","lifetime":"ephemeral","keep":{"restart":"never"}},
                      {"id":"container:unstated","image":"busybox:1.37.0","lifetime":"ephemeral","keep":{"start":"manual"}},
                      {"id":"container:stable","image":"busybox:1.37.0","lifetime":"stable","keep":{"restart":"always"}},
                      {"id":"container:expiring","image":"busybox:1.37.0","lifetime":{"expiring":{"time":"2d"}},"keep":{"restart":"always"}}],
        "daemons":[{"id":"daemon:a","command":["a"],"after":["daemon:b","daemon:c"]},{"id":"daemon:b","command":["b"],"after":["daemon:d"]},
                   {"id":"daemon:c","command":["c"],"after":["daemon:d"]},{"id":"daemon:d","command":["d"]},
                   {"id":"daemon:exporter","command":["exporter","--port","9100"],"binary":{"file":"./bin/exporter"}},
                   {"id":"daemon:uploaded","command":["uploaded"],"binary":{"file":"uploaded"}},
                   {"id":"daemon:rooted","command":["/opt/sync/sync"],"binary":{"file":"./bin/exporter"}}]}"#,
    || Ok(Vec::new())
)]
fn local_is_checked_by_each_rule_together(#[case] fields: &str, #[case] want: fn() -> Result<Vec<Refusal>, Refusal>) -> Result<(), Refusal> {
    assert_refusals(&with_local(fields), checked, &want()?, "local");
    Ok(())
}
