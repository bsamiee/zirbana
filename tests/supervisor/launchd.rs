use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::host::{Os, Scope};
use zirbana_plan::folder::EngineHome;
use zirbana_supervisor::housekeeping::timer;
use zirbana_supervisor::jobs::{File, Kind};

use super::{home, local, rendered, sole};

pub(super) fn property_list(rendered: BTreeMap<PathBuf, File>) -> Result<Value, Box<dyn core::error::Error>> {
    let [file] = rendered.into_values().collect::<Vec<_>>().try_into().map_err(|files: Vec<File>| format!("expected one property list, got {}", files.len()))?;
    Ok(serde_json::to_value(plist::from_bytes::<plist::Dictionary>(&file.bytes)?)?)
}

// --- [JOBS] ----------------------------------------------------------------------------

#[rstest]
#[case::login_defaults(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#,
    "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist",
    "/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--watch"],"KeepAlive":{"SuccessfulExit":false},
        "ExitTimeOut":10,"WorkingDirectory":"/Users/dev/.zirbana"})
)]
#[case::escaped_values_and_limits(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--from","a&b<c>",""],
        "env":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},"cwd":"/srv/sync","limits":{"files":4096},
        "logs":{"maxSize":"1GiB","maxFiles":3},"keep":{"restart":"always","stop":{"within":"1s 1us"}}}"#,
    "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist",
    "/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--from","a&b<c>",""],"EnvironmentVariables":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},
        "KeepAlive":true,"ExitTimeOut":2,"WorkingDirectory":"/srv/sync","HardResourceLimits":{"NumberOfFiles":4096},
        "SoftResourceLimits":{"NumberOfFiles":4096},"ZirbanaLogsMaxSize":1_073_741_824,"ZirbanaLogsMaxFiles":3})
)]
#[case::system_daemon_as_another_user(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system","user":"backup","keep":{"start":"manual","restart":"never"}}"#,
    "/var/lib/zirbana/daemons/zirbana.tools.local.sync.plist",
    "/var/lib/zirbana/logs/zirbana.tools.local.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync"],"UserName":"backup","LimitLoadToSessionType":["System"],"ExitTimeOut":10,
        "WorkingDirectory":"/var/lib/zirbana"})
)]
fn launchd_reads_a_job_with_its_scope_arguments_limits_and_lifecycle(#[case] row: &str, #[case] path: &str, #[case] log: &str, #[case] settings: Value) -> Result<(), Box<dyn core::error::Error>> {
    let files = rendered(Os::Macos, &sole(&local(row)?, Os::Macos)?)?;
    assert_eq!(files.iter().map(|(path, file)| (path.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), Kind::List)], "{row}");
    let mut want = json!({
        "Label":"zirbana.tools.local.sync", "RunAtLoad":true, "LimitLoadToSessionType":["Aqua","Background"],
        "StandardOutPath":log, "StandardErrorPath":log,
        "EnvironmentVariables":{"PATH":"/usr/bin:/bin:/usr/sbin:/sbin"},
        "ZirbanaLogsMaxSize":50_000_000, "ZirbanaLogsMaxFiles":1,
    });
    want.as_object_mut().ok_or("expected property list dictionary")?.extend(settings.as_object().ok_or("expected launchd overrides")?.clone());
    assert_eq!(property_list(files)?, want, "{row}");
    Ok(())
}

// --- [TIMER] ---------------------------------------------------------------------------

#[rstest]
#[case::user(Scope::User, "/Users/dev/Library/LaunchAgents", "/Users/dev/.zirbana", &["--home", "/Users/dev"], json!(["Aqua","Background"]))]
#[case::system(Scope::System, "/Library/LaunchDaemons", "/usr/local/sbin/zirbana", &["--system"], json!(["System"]))]
fn launchd_timer_runs_the_installed_engine_each_quarter_hour(
    #[case] scope: Scope,
    #[case] folder: &str,
    #[case] installed: &str,
    #[case] arguments: &[&str],
    #[case] session: Value,
) -> Result<(), Box<dyn core::error::Error>> {
    let files = timer(Os::Macos, EngineHome::new(scope, home(Os::Macos)))?;
    let path = files.keys().next().ok_or("timer path")?.clone();
    let list = property_list(files)?;
    let label = list.get("Label").and_then(Value::as_str).ok_or("timer label")?;
    assert_eq!(path, Path::new(folder).join(format!("{label}.plist")));
    let command = list.get("ProgramArguments").and_then(Value::as_array).ok_or("timer command")?;
    let binary = format!("{installed}/engine/{}/zirbana", env!("CARGO_PKG_VERSION"));
    let ending = [binary.as_str(), "tend"].into_iter().chain(arguments.iter().copied()).map(|argument| json!(argument)).collect::<Vec<_>>();
    assert!(command.ends_with(&ending), "timer command {command:?}");
    assert_eq!((&command[0], &command[1], &command[3], &command[4]), (&json!("/bin/sh"), &json!("-c"), &json!(label), &json!(path)));
    assert_eq!(
        (list.get("LimitLoadToSessionType"), list.get("RunAtLoad").and_then(Value::as_bool), list.get("StartCalendarInterval")),
        (Some(&session), Some(true), Some(&json!([{"Minute":0},{"Minute":15},{"Minute":30},{"Minute":45}]))),
        "timer for {scope:?}"
    );
    Ok(())
}
