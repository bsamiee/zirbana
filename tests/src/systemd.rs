use core::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::DocumentError;
use zirbana_planner::PlanError;
use zirbana_planner::folder::Home;
use zirbana_planner::supervisor::{File, files, prefixed, timer};
use zirbana_resolver::{Resources, resolved};
use zirbana_types::{Name, Os, Refusal, Scope};

use crate::document::decode;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("a case meant to resolve is refused, first {}", .0.first())]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Text(#[from] FromUtf8Error),
    #[error("a case states no daemon `sync`")]
    Unstated,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn texts(written: BTreeMap<PathBuf, File>) -> Result<BTreeMap<PathBuf, String>, FromUtf8Error> { written.into_iter().map(|(path, file)| Ok((path, String::from_utf8(file.bytes)?))).collect() }

fn printed(written: &BTreeMap<PathBuf, String>) -> String { written.iter().map(|(path, text)| format!("{}\n{text}", path.display())).collect::<Vec<_>>().join("\n") }

fn rendered(stated: &str, home: &str) -> Result<BTreeMap<PathBuf, String>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{stated}]}}}}"#))?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Linux).map_err(Failure::Resolved)?;
    let wanted = Name::try_new("sync")?;
    let sync = daemons.iter().find(|candidate| *candidate.id.name() == wanted).ok_or(Failure::Unstated)?;
    Ok(texts(files(Os::Linux, &prefixed(&document.backend, &Name::try_new("local")?), sync, Path::new(home))?)?)
}

// --- [UNITS]

#[rstest]
#[case::login_daemon_of_its_defaults(r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#, "systemd-unit-defaults")]
#[case::boot_daemon_stating_every_field(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"scope":"system","env":{"LOG":"warn"},"cwd":"/srv/sync","user":"backup",
        "limits":{"memory":"1GiB","cpus":2,"files":4096},"after":["daemon:net"],"logs":{"maxSize":"100 MB"},
        "keep":{"start":"boot","restart":"always","attempts":5,"ready":"notify","stop":{"signal":"HUP","within":"45s"}}},
       {"id":"daemon:net","command":["/opt/net/net"],"scope":"system"}"#,
    "systemd-unit-every-field"
)]
#[case::manual_daemon_that_never_restarts(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"keep":{"start":"manual","restart":"never","ready":{"tcp":9100,"within":"30s"},"stop":{"within":"1s 1us"}}}"#,
    "systemd-unit-manual"
)]
fn each_daemon_renders_its_unit_and_environment_file(#[case] stated: &str, #[case] snapshot: &str) -> Outcome {
    let written = printed(&rendered(stated, "/home/dev")?).replace(concat!("/engine/", env!("CARGO_PKG_VERSION"), "/"), "/engine/<version>/");
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!(snapshot, written) });
    Ok(())
}

#[rstest]
#[case::arguments(
    r#""command":["/opt/sync/sync","AZaz09_./:@+,=-","two words","say\"hi\"","a\\b","$HOME","100%","",";","first\nsecond\rthird","a\\nb"]"#,
    "/home/dev",
    r#"ExecStart=:/opt/sync/sync AZaz09_./:@+,=- "two words" "say\"hi\"" "a\\b" "$HOME" "100%%" "" ";" "first\nsecond\rthird" "a\\nb""#
)]
#[case::program_of_a_space_a_dollar_and_a_percent(r#""command":["/opt/my $dir/sync%1","--watch"]"#, "/home/dev", r#"ExecStart=:"/opt/my $dir/sync%%1" --watch"#)]
#[case::folder_of_a_percent_ending_in_an_escaped_backslash(r#""command":["/opt/sync/sync"],"cwd":"/srv/100% a\\\\""#, "/home/dev", r"WorkingDirectory=/srv/100%% a\\")]
#[case::home_of_a_percent(r#""command":["/opt/sync/sync"]"#, "/home/ops%1", "EnvironmentFile=/home/ops%%1/.zirbana/daemons/zirbana.tools.local.sync.env")]
#[case::probe_of_a_system_daemon_run_by_the_engine_s_own_copy(
    r#""command":["/opt/sync/sync"],"scope":"system","keep":{"ready":{"exec":["test","-e","/run/100% $up"],"within":"1m 30s"}}"#,
    "/home/dev",
    r#"ExecStartPost=+:/usr/local/sbin/zirbana/engine/<version>/zirbana probe --system zirbana.tools.local.sync "{\"exec\":[\"test\",\"-e\",\"/run/100%% $up\"],\"within\":\"1m 30s\"}""#
)]
fn each_value_is_written_as_systemd_reads_it(#[case] fields: &str, #[case] home: &str, #[case] want: &str) -> Outcome {
    let want = want.replace("<version>", env!("CARGO_PKG_VERSION"));
    let written = rendered(&format!(r#"{{"id":"daemon:sync",{fields}}}"#), home)?;
    assert!(written.values().any(|text| text.lines().any(|line| line == want)), "{fields} under {home} writes the line {want}, in:\n{}", printed(&written));
    Ok(())
}

#[rstest]
#[case::folder_holding_a_line_break(r#","cwd":"/srv/a\nExecStartPre=/bin/false""#, "/home/dev", "/srv/a\nExecStartPre=/bin/false")]
#[case::folder_holding_a_carriage_return(r#","cwd":"/srv/a\rb""#, "/home/dev", "/srv/a\rb")]
#[case::home_holding_a_nul("", "/home/a\0b", "/home/a\0b/.zirbana/")]
#[case::folder_ending_in_a_backslash(r#","cwd":"/srv/a\\""#, "/home/dev", "/srv/a\\")]
fn value_a_unit_would_not_read_on_its_own_line_is_refused(#[case] fields: &str, #[case] home: &str, #[case] want: &str) {
    let outcome = rendered(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync"]{fields}}}"#), home);
    assert_matches!(outcome, Err(Failure::Plan(PlanError::Broken { value })) if value.starts_with(want), "{fields} under {home:?}");
}

#[test]
fn each_variable_is_a_line_of_its_environment_file_in_byte_order_of_names() -> Outcome {
    let env = r#"{"PATH":"/opt/my bin","lower":"","Zed":"AZaz09_./:@+,=-","_under":"say \"hi\" a\\b $HOME 100%","CR":"x\ny\rz"}"#;
    let written = rendered(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync"],"env":{env}}}"#), "/home/dev")?;
    let want = concat!("CR=\"x\ny\rz\"\n", "PATH=\"/opt/my bin\"\n", "Zed=AZaz09_./:@+,=-\n", r#"_under="say \"hi\" a\\b $HOME 100%""#, "\n", "lower=\n");
    assert_eq!(written.get(Path::new("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env")).map(String::as_str), Some(want), "env {env}");
    Ok(())
}

// --- [TIMER]

#[rstest]
#[case::user_timer_of_a_home_needing_quotes(Scope::User, "/home/d $v%1", "systemd-timer-user")]
#[case::system_timer(Scope::System, "/home/dev", "systemd-timer-system")]
fn tend_on_linux_is_a_persistent_timer_running_the_own_copy(#[case] scope: Scope, #[case] home: &str, #[case] snapshot: &str) -> Outcome {
    let written = printed(&texts(timer(Os::Linux, Home::new(scope, Path::new(home)))?)?).replace(concat!("/engine/", env!("CARGO_PKG_VERSION"), "/"), "/engine/<version>/");
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!(snapshot, written) });
    Ok(())
}
