use core::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use itertools::Itertools;
use rstest::rstest;
use zirbana::daemon::Scope;
use zirbana::host::Os;
use zirbana::host::paths::EngineHome;
use zirbana::names::Name;
use zirbana_service_manager::SupervisorError;
use zirbana_service_manager::housekeeping::timer;
use zirbana_service_manager::jobs::{File, Kind, files};

use super::{daemons, local, prefix};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Fixture(#[from] super::Failure),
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
    let document = local(stated).map_err(super::Failure::from)?;
    let daemons = daemons(&document, Os::Linux)?;
    let wanted = Name::try_new("sync").map_err(super::Failure::from)?;
    let sync = daemons.iter().find(|candidate| *candidate.id.name() == wanted).ok_or(Failure::Unstated)?;
    Ok(texts(files(Os::Linux, &prefix().map_err(super::Failure::from)?, sync, Path::new(home))?)?)
}

// --- [UNITS]

#[rstest]
#[case::login_defaults(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#,
    "/home/dev/.config/systemd/user",
    "/home/dev/.zirbana",
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["StartLimitIntervalSec=0"],
    &["Type=exec", "ExecStart=:/opt/sync/sync --watch", "WorkingDirectory=/home/dev/.zirbana", "Restart=on-failure", "TimeoutStopSec=10"],
    &["WantedBy=default.target"],
)]
#[case::system_daemon_with_limits_and_dependencies(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"],"scope":"system","env":{"LOG":"warn"},"cwd":"/srv/sync","user":"backup",
        "limits":{"memory":"1GiB","cpus":2,"files":4096},"after":["daemon:net"],
        "keep":{"start":"boot","restart":"always","attempts":5,"ready":"notify","stop":{"signal":"HUP","within":"45s"}}},
       {"id":"daemon:net","command":["/opt/net/net"],"scope":"system"}"#,
    "/etc/systemd/system",
    "/var/lib/zirbana",
    "LOG=warn\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["After=zirbana.tools.local.net.service", "Wants=zirbana.tools.local.net.service", "StartLimitBurst=5", "StartLimitIntervalSec=infinity"],
    &["Type=notify", "TimeoutStartSec=60", "ExecStart=:/opt/sync/sync --watch", "User=backup",
        "WorkingDirectory=/srv/sync", "MemoryMax=1073741824", "CPUQuota=200%", "LimitNOFILE=4096", "Restart=always",
        "KillSignal=SIGHUP", "TimeoutStopSec=45"],
    &["WantedBy=multi-user.target"],
)]
#[case::manual_daemon(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"keep":{"start":"manual","restart":"never","stop":{"within":"1s 1us"}}}"#,
    "/home/dev/.config/systemd/user",
    "/home/dev/.zirbana",
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n",
    &["StartLimitIntervalSec=0"],
    &["Type=exec", "ExecStart=:/opt/sync/sync", "WorkingDirectory=/home/dev/.zirbana", "Restart=no", "TimeoutStopSec=2"],
    &[],
)]
fn systemd_reads_unit_dependencies_process_settings_and_install_target_in_their_own_sections(
    #[case] stated: &str,
    #[case] units: &str,
    #[case] home: &str,
    #[case] variables: &str,
    #[case] requirements: &[&str],
    #[case] execution: &[&str],
    #[case] enrollment: &[&str],
) -> Result<(), Failure> {
    let written = rendered(stated, "/home/dev")?;
    let unit = Path::new(units).join("zirbana.tools.local.sync.service");
    let environment = Path::new(home).join("daemons/zirbana.tools.local.sync.env");
    let service = written.get(&unit).ok_or(Failure::Unstated)?;
    assert_eq!(written.get(&environment).map(String::as_str), Some(variables));
    assert_eq!(written.len(), 2);
    let env = format!("EnvironmentFile={}", environment.display());
    let mut execution = [env.as_str(), "StandardOutput=journal", "StandardError=journal"].into_iter().chain(execution.iter().copied()).collect::<Vec<_>>();
    execution.sort_unstable();
    let mut requirements = requirements.to_vec();
    requirements.sort_unstable();
    let mut want = BTreeMap::from([("Unit", requirements), ("Service", execution)]);
    want.extend((!enrollment.is_empty()).then(|| ("Install", enrollment.to_vec())));
    assert_eq!(sections(service)?, want, "{stated}");
    Ok(())
}

pub(super) fn sections(unit: &str) -> Result<BTreeMap<&str, Vec<&str>>, super::Failure> {
    Ok(unit
        .trim_start_matches('[')
        .split("\n[")
        .map(|section| section.split_once("]\n").ok_or(super::Failure::Unit))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .into_group_map()
        .into_iter()
        .map(|(name, directives)| (name, directives.into_iter().flat_map(str::lines).filter(|line| !line.is_empty()).sorted_unstable().collect()))
        .collect())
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
fn each_value_is_written_as_systemd_reads_it(#[case] fields: &str, #[case] home: &str, #[case] want: &str) -> Result<(), Failure> {
    let written = rendered(&format!(r#"{{"id":"daemon:sync",{fields}}}"#), home)?;
    let key = want.split_once('=').ok_or(Failure::Unstated)?.0;
    let directives = written.iter().find(|(path, _)| path.extension().is_some_and(|ext| ext == "service")).map(|(_, text)| sections(text)).ok_or(Failure::Unstated)??;
    let service = directives.get("Service").ok_or(Failure::Unstated)?;
    assert_eq!(service.iter().copied().filter(|line| line.split_once('=').is_some_and(|(name, _)| name == key)).collect::<Vec<_>>(), [want], "{fields} under {home}:\n{}", printed(&written));
    Ok(())
}

#[test]
fn a_systemd_exec_probe_runs_as_the_service_user_and_shares_its_start_deadline() -> Result<(), Failure> {
    let written = rendered(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system","user":"backup",
            "keep":{"ready":{"exec":["test","-e","/run/100% $up"],"within":"1m 30s 125ms"},"stop":{"within":"2s"}}}"#,
        "/home/dev",
    )?;
    let path = Path::new("/etc/systemd/system/zirbana.tools.local.sync.service");
    let service = sections(written.get(path).ok_or(Failure::Unstated)?)?;
    let directives = service.get("Service").ok_or(Failure::Unstated)?;
    let probe = concat!(
        "ExecStartPost=:/usr/local/sbin/zirbana/engine/",
        env!("CARGO_PKG_VERSION"),
        r#"/zirbana probe zirbana.tools.local.sync "{\"exec\":[\"test\",\"-e\",\"/run/100%% $up\"],\"within\":\"1m 30s 125ms\"}""#
    );
    let lifecycle = ["ExecStartPost", "TimeoutStartSec", "TimeoutStopSec", "Type", "User"];
    assert_eq!(
        directives.iter().copied().filter(|line| line.split_once('=').is_some_and(|(key, _)| lifecycle.contains(&key))).collect::<Vec<_>>(),
        [probe, "TimeoutStartSec=92125000us", "TimeoutStopSec=2", "Type=exec", "User=backup"],
        "the post-start command must run under User=backup, preserve argument literals and have time to finish",
    );
    Ok(())
}

#[rstest]
#[case::folder_holding_a_line_break(r#","cwd":"/srv/a\nExecStartPre=/bin/false""#, "/home/dev", "/srv/a\nExecStartPre=/bin/false")]
#[case::folder_holding_a_carriage_return(r#","cwd":"/srv/a\rb""#, "/home/dev", "/srv/a\rb")]
#[case::home_holding_a_nul("", "/home/a\0b", "/home/a\0b/.zirbana/daemons/zirbana.tools.local.sync.env")]
#[case::folder_ending_in_a_backslash(r#","cwd":"/srv/a\\""#, "/home/dev", "/srv/a\\")]
fn value_a_unit_would_not_read_on_its_own_line_is_refused(#[case] fields: &str, #[case] home: &str, #[case] want: &str) {
    let outcome = rendered(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync"]{fields}}}"#), home);
    assert_matches!(&outcome, Err(Failure::Plan(SupervisorError::Broken { value })) if value == want, "{fields} under {home:?}: {outcome:?}");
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
    let outputs = timer(Os::Linux, EngineHome::new(scope, Path::new(home)))?;
    assert_eq!(outputs.values().map(|file| file.kind).collect::<Vec<_>>(), [Kind::Service, Kind::Timer]);
    let written = texts(outputs)?;
    let [timer, service] = ["timer", "service"].map(|extension| written.iter().find(|(path, _)| path.extension().is_some_and(|kind| kind == extension)));
    let (timer_path, timer) = timer.ok_or(Failure::Unstated)?;
    let (service_path, service) = service.ok_or(Failure::Unstated)?;
    assert_eq!(written.len(), 2);
    assert_eq!((timer_path.parent(), service_path.parent(), timer_path.file_stem()), (Some(Path::new(units)), Some(Path::new(units)), service_path.file_stem()));
    let timer = sections(timer)?;
    let calendar = timer
        .get("Timer")
        .and_then(|directives| match directives.as_slice() {
            [calendar, "Persistent=true"] => Some(*calendar),
            _ => None,
        })
        .ok_or(Failure::Unstated)?;
    let minutes = calendar.strip_prefix("OnCalendar=*-*-* *:").and_then(|calendar| calendar.strip_suffix(":00 UTC")).ok_or(Failure::Unstated)?;
    let phase = minutes.split(',').next().and_then(|minute| minute.parse::<u8>().ok()).filter(|&minute| minute < 15).ok_or(Failure::Unstated)?;
    assert_eq!(minutes, format!("{phase:02},{:02},{:02},{:02}", phase + 15, phase + 30, phase + 45));
    assert_eq!(timer, BTreeMap::from([("Timer", vec![calendar, "Persistent=true"]), ("Install", vec!["WantedBy=timers.target"])]));
    let directives = sections(service)?;
    let unit = directives.get("Service").ok_or(Failure::Unstated)?;
    assert_matches!(unit.as_slice(), [exec, "IOSchedulingClass=idle", "Nice=1", "Type=oneshot"]
        if exec.starts_with("ExecStart=:/bin/sh -c ") && exec.ends_with(command), "{service}");
    Ok(())
}
