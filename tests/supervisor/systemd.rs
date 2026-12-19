use core::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{DocumentError, Name, Os, Refusal, Scope};
use zirbana_plan::{EngineHome, Resources, resolved};
use zirbana_supervisor::{File, SupervisorError, files, prefixed, timer};

use crate::document::decode;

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
    Plan(#[from] SupervisorError),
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
#[case::login_defaults(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#,
    "/home/dev/.config/systemd/user",
    "/home/dev/.zirbana",
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["[Service]", "Type=exec", "ExecStart=:/opt/sync/sync --watch", "Restart=on-failure", "TimeoutStopSec=10", "WantedBy=default.target"],
)]
#[case::system_daemon_with_limits_and_dependencies(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"scope":"system","env":{"LOG":"warn"},"cwd":"/srv/sync","user":"backup",
        "limits":{"memory":"1GiB","cpus":2,"files":4096},"after":["daemon:net"],
        "keep":{"start":"boot","restart":"always","attempts":5,"ready":"notify","stop":{"signal":"HUP","within":"45s"}}},
       {"id":"daemon:net","command":["/opt/net/net"],"scope":"system"}"#,
    "/etc/systemd/system",
    "/var/lib/zirbana",
    "LOG=warn\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["After=zirbana.tools.local.net.service", "Wants=zirbana.tools.local.net.service", "StartLimitBurst=5", "Type=notify", "User=backup",
        "WorkingDirectory=/srv/sync", "MemoryMax=1073741824", "CPUQuota=200%", "LimitNOFILE=4096", "Restart=always",
        "KillSignal=SIGHUP", "TimeoutStopSec=45", "WantedBy=multi-user.target"],
)]
#[case::manual_daemon(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"keep":{"start":"manual","restart":"never","ready":{"tcp":9100,"within":"30s"},"stop":{"within":"1s 1us"}}}"#,
    "/home/dev/.config/systemd/user",
    "/home/dev/.zirbana",
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["Restart=no", "TimeoutStopSec=2", "TimeoutStartSec=infinity"],
)]
fn systemd_reads_scope_dependencies_limits_and_environment(#[case] stated: &str, #[case] units: &str, #[case] home: &str, #[case] variables: &str, #[case] settings: &[&str]) -> Result<(), Failure> {
    let written = rendered(stated, "/home/dev")?;
    let unit = Path::new(units).join("zirbana.tools.local.sync.service");
    let environment = Path::new(home).join("daemons/zirbana.tools.local.sync.env");
    let service = written.get(&unit).ok_or(Failure::Unstated)?;
    assert_eq!(written.get(&environment).map(String::as_str), Some(variables));
    assert_eq!(written.len(), 2);
    assert!(service.lines().any(|line| line == format!("EnvironmentFile={}", environment.display())));
    for setting in settings {
        assert!(service.lines().any(|line| line == *setting), "{setting} in {service}");
    }
    assert_eq!(service.contains("[Install]"), settings.iter().any(|setting| setting.starts_with("WantedBy=")));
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
fn each_value_is_written_as_systemd_reads_it(#[case] fields: &str, #[case] home: &str, #[case] want: &str) -> Result<(), Failure> {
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
    assert_matches!(outcome, Err(Failure::Plan(SupervisorError::Broken { value })) if value.starts_with(want), "{fields} under {home:?}");
}

#[test]
fn each_variable_is_a_line_of_its_environment_file_in_byte_order_of_names() -> Result<(), Failure> {
    let env = r#"{"PATH":"/opt/my bin","lower":"","Zed":"AZaz09_./:@+,=-","_under":"say \"hi\" a\\b $HOME 100%","CR":"x\ny\rz"}"#;
    let written = rendered(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync"],"env":{env}}}"#), "/home/dev")?;
    let want = concat!("CR=\"x\ny\rz\"\n", "PATH=\"/opt/my bin\"\n", "Zed=AZaz09_./:@+,=-\n", r#"_under="say \"hi\" a\\b $HOME 100%""#, "\n", "lower=\n");
    assert_eq!(written.get(Path::new("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env")).map(String::as_str), Some(want), "env {env}");
    Ok(())
}

// --- [TIMER]

#[rstest]
#[case::user(Scope::User, "/home/d $v%1", "/home/d $v%1/.config/systemd/user",
    concat!(r#""/home/d $v%%1/.zirbana/engine/"#, env!("CARGO_PKG_VERSION"), r#"/zirbana" tend --home "/home/d $v%%1""#))]
#[case::system(Scope::System, "/home/dev", "/etc/systemd/system",
    concat!("/usr/local/sbin/zirbana/engine/", env!("CARGO_PKG_VERSION"), "/zirbana tend --system"))]
fn systemd_timer_persists_and_runs_the_installed_engine(#[case] scope: Scope, #[case] home: &str, #[case] units: &str, #[case] command: &str) -> Result<(), Failure> {
    let written = texts(timer(Os::Linux, EngineHome::new(scope, Path::new(home)))?)?;
    let [timer, service] = ["timer", "service"].map(|extension| written.iter().find(|(path, _)| path.extension().is_some_and(|kind| kind == extension)));
    let (timer_path, timer) = timer.ok_or(Failure::Unstated)?;
    let (service_path, service) = service.ok_or(Failure::Unstated)?;
    assert_eq!(written.len(), 2);
    assert_eq!((timer_path.parent(), service_path.parent(), timer_path.file_stem()), (Some(Path::new(units)), Some(Path::new(units)), service_path.file_stem()));
    assert!(timer.lines().any(|line| line == "OnCalendar=*:0/15"));
    assert!(timer.lines().any(|line| line == "Persistent=true"));
    assert!(service.lines().any(|line| line.starts_with("ExecStart=") && line.ends_with(command)), "{service}");
    Ok(())
}
