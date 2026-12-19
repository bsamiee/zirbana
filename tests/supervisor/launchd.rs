use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::{Name, Os, Scope};
use zirbana_plan::{EngineHome, Resources, resolved};
use zirbana_supervisor::{File, SupervisorError, files, prefixed, timer};

use crate::document::decode;

fn property_list(rendered: BTreeMap<PathBuf, File>) -> Result<Value, Box<dyn core::error::Error>> {
    let [file] = rendered.into_values().collect::<Vec<_>>().try_into().map_err(|files: Vec<File>| format!("expected one property list, got {}", files.len()))?;
    Ok(serde_json::to_value(plist::from_bytes::<plist::Dictionary>(&file.bytes)?)?)
}

// --- [JOBS] ----------------------------------------------------------------------------

#[rstest]
#[case::login_defaults(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#,
    json!({"ProgramArguments":["/opt/sync/sync","--watch"],"KeepAlive":{"SuccessfulExit":false},"LimitLoadToSessionType":["Aqua","Background"],
        "ExitTimeOut":10,"WorkingDirectory":"/Users/dev/.zirbana"})
)]
#[case::escaped_values_and_limits(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync","--from","a&b<c>",""],
        "env":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},"cwd":"/srv/sync","limits":{"files":4096},
        "logs":{"maxSize":"1GiB"},"keep":{"restart":"always","stop":{"within":"1s 1us"}}}"#,
    json!({"ProgramArguments":["/opt/sync/sync","--from","a&b<c>",""],"EnvironmentVariables":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},
        "KeepAlive":true,"ExitTimeOut":2,"WorkingDirectory":"/srv/sync","HardResourceLimits":{"NumberOfFiles":4096},
        "SoftResourceLimits":{"NumberOfFiles":4096},"ZirbanaLogsMaxSize":1_073_741_824})
)]
#[case::system_daemon_as_another_user(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system","user":"backup","keep":{"start":"manual","restart":"never"}}"#,
    json!({"ProgramArguments":["/opt/sync/sync"],"UserName":"backup","LimitLoadToSessionType":["System"],
        "WorkingDirectory":"/var/lib/zirbana","KeepAlive":null})
)]
fn launchd_reads_the_job_arguments_limits_and_lifecycle(#[case] row: &str, #[case] want: Value) -> Result<(), Box<dyn core::error::Error>> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{row}]}}}}"#))?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Macos).map_err(SupervisorError::Refused)?;
    let [daemon] = daemons.as_slice() else { return Err("expected one resolved daemon".into()) };
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let list = property_list(files(Os::Macos, &prefix, daemon, Path::new("/Users/dev"))?)?;
    assert_eq!(list.get("Label").and_then(Value::as_str), Some("zirbana.tools.local.sync"));
    for (key, value) in want.as_object().ok_or("job expectations")? {
        assert_eq!(list.get(key), (!value.is_null()).then_some(value), "{key} for {row}");
    }
    Ok(())
}

// --- [TIMER] ---------------------------------------------------------------------------

#[rstest]
#[case::user(Scope::User, "/Users/dev/.zirbana", &["--home", "/Users/dev"], json!(["Aqua","Background"]))]
#[case::system(Scope::System, "/usr/local/sbin/zirbana", &["--system"], json!(["System"]))]
fn launchd_timer_runs_the_installed_engine_each_quarter_hour(
    #[case] scope: Scope,
    #[case] installed: &str,
    #[case] arguments: &[&str],
    #[case] session: Value,
) -> Result<(), Box<dyn core::error::Error>> {
    let list = property_list(timer(Os::Macos, EngineHome::new(scope, Path::new("/Users/dev")))?)?;
    let command = list.get("ProgramArguments").and_then(Value::as_array).ok_or("timer command")?;
    let binary = format!("{installed}/engine/{}/zirbana", env!("CARGO_PKG_VERSION"));
    let ending = [binary.as_str(), "tend"].into_iter().chain(arguments.iter().copied()).map(|argument| json!(argument)).collect::<Vec<_>>();
    assert!(command.ends_with(&ending), "timer command {command:?}");
    assert_eq!(
        (list.get("LimitLoadToSessionType"), list.get("RunAtLoad").and_then(Value::as_bool), list.get("StartCalendarInterval")),
        (Some(&session), Some(true), Some(&json!([{"Minute":0},{"Minute":15},{"Minute":30},{"Minute":45}]))),
        "timer for {scope:?}"
    );
    Ok(())
}
