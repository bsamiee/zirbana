use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::host::Os;
use zirbana_service_manager::{File, FileKind};

use super::{local, rendered, sole};

pub(super) fn property_list(rendered: &BTreeMap<PathBuf, File>) -> Result<Value, Box<dyn core::error::Error>> {
    let mut files = rendered.values();
    let file = match (files.next(), files.next()) {
        (Some(file), None) if file.kind == FileKind::PropertyList => Ok(file),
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
        "keep":{"restart":"always","stop":{"within":"1s 1us"}}}"#,
    "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist",
    "/Users/dev/.zirbana/logs/zirbana.tools.local.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--from","a&b<c>",""],"EnvironmentVariables":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},
        "KeepAlive":true,"ExitTimeOut":2,"WorkingDirectory":"/srv/sync","HardResourceLimits":{"NumberOfFiles":4096},
        "SoftResourceLimits":{"NumberOfFiles":4096}})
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
    assert_eq!(files.iter().map(|(target, file)| (target.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), FileKind::PropertyList)], "{row}");
    let mut want = json!({
        "Label":"zirbana.tools.local.sync", "RunAtLoad":true, "LimitLoadToSessionType":["Aqua","Background"],
        "StandardOutPath":log, "StandardErrorPath":log,
        "EnvironmentVariables":{"PATH":"/usr/bin:/bin:/usr/sbin:/sbin"},
    });
    want.as_object_mut().ok_or("expected property list dictionary")?.extend(settings.as_object().ok_or("expected launchd overrides")?.clone());
    assert_eq!(property_list(&files)?, want, "{row}");
    Ok(())
}
