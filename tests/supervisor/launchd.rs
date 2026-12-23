use core::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::daemon::Scope;
use zirbana::host::Os;
use zirbana::host::paths::EngineHome;
use zirbana_service_manager::housekeeping::timer;
use zirbana_service_manager::jobs::{File, Kind};

use super::{local, rendered, sole};

pub(super) fn property_list(rendered: &BTreeMap<PathBuf, File>) -> Result<Value, Box<dyn core::error::Error>> {
    let mut files = rendered.values();
    let file = match (files.next(), files.next()) {
        (Some(file), None) if file.kind == Kind::List => Ok(file),
        _ => Err(format!("expected one property list, got {:?}", rendered.keys())),
    }?;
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
    assert_eq!(files.iter().map(|(target, file)| (target.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), Kind::List)], "{row}");
    let mut want = json!({
        "Label":"zirbana.tools.local.sync", "RunAtLoad":true, "LimitLoadToSessionType":["Aqua","Background"],
        "StandardOutPath":log, "StandardErrorPath":log,
        "EnvironmentVariables":{"PATH":"/usr/bin:/bin:/usr/sbin:/sbin"},
        "ZirbanaLogsMaxSize":50_000_000, "ZirbanaLogsMaxFiles":1,
    });
    want.as_object_mut().ok_or("expected property list dictionary")?.extend(settings.as_object().ok_or("expected launchd overrides")?.clone());
    assert_eq!(property_list(&files)?, want, "{row}");
    Ok(())
}

// --- [TIMER] ---------------------------------------------------------------------------

#[rstest]
#[case::user(
    Scope::User, "/Users/d $v%1", "/Users/d $v%1/Library/LaunchAgents", "/Users/d $v%1/.zirbana", "/Users/d $v%1/.zirbana",
    &["--home", "/Users/d $v%1"], json!(["Aqua","Background"])
)]
#[case::system(
    Scope::System, "/Users/dev", "/Library/LaunchDaemons", "/usr/local/sbin/zirbana", "/var/lib/zirbana", &["--system"], json!(["System"])
)]
fn launchd_timer_runs_the_installed_engine_each_quarter_hour(
    #[case] scope: Scope,
    #[case] home: &str,
    #[case] folder: &str,
    #[case] installed: &str,
    #[case] data: &str,
    #[case] arguments: &[&str],
    #[case] session: Value,
) -> Result<(), Box<dyn core::error::Error>> {
    let files = timer(Os::Macos, EngineHome::new(scope, Path::new(home)))?;
    let (path, file) = files.first_key_value().ok_or("timer path")?;
    assert_eq!(file.kind, Kind::List, "launchd timer for {scope:?}: {path:?}");
    let list = property_list(&files)?;
    let label = list.get("Label").and_then(Value::as_str).ok_or("timer label")?;
    assert_eq!(path, &Path::new(folder).join(format!("{label}.plist")));
    let command = list.get("ProgramArguments").and_then(Value::as_array).ok_or("timer command")?;
    let binary = format!("{installed}/engine/{}/zirbana", env!("CARGO_PKG_VERSION"));
    let (shell, mode, script, rest) = match command.as_slice() {
        [shell, mode, script, rest @ ..] => Ok((shell, mode, script, rest)),
        _ => Err(format!("timer command must pass arguments to its shell wrapper, got {command:?}")),
    }?;
    assert_eq!([shell, mode], [&json!("/bin/sh"), &json!("-c")], "{command:?}");
    assert_matches!(script.as_str(), Some(body) if !body.is_empty(), "{command:?}");
    let cleanup = [json!(label), json!(path), json!(format!("{data}/logs/{label}.log")), json!(format!("{data}/logs")), json!(data)];
    assert_eq!(
        rest,
        cleanup.into_iter().chain([json!(binary), json!("tend")]).chain(arguments.iter().map(|argument| json!(argument))).collect::<Vec<_>>(),
        "{scope:?} timer arguments and owned cleanup paths",
    );
    let minutes = list.get("StartCalendarInterval").and_then(Value::as_array).ok_or("quarter-hour calendar")?;
    let phase = minutes.first().and_then(|slot| slot.get("Minute")?.as_u64()).filter(|&minute| minute < 15).ok_or("first run is in the first quarter-hour")?;
    assert_eq!(
        ["LimitLoadToSessionType", "RunAtLoad", "StartCalendarInterval", "StartInterval", "KeepAlive", "StandardOutPath", "StandardErrorPath"].map(|key| list.get(key).unwrap_or(&Value::Null)),
        [
            &session,
            &json!(true),
            &json!([phase, phase + 15, phase + 30, phase + 45].map(|minute| json!({"Minute":minute}))),
            &Value::Null,
            &Value::Null,
            &json!(format!("{data}/logs/{label}.log")),
            &json!(format!("{data}/logs/{label}.log"))
        ],
        "timer for {scope:?}"
    );
    Ok(())
}
