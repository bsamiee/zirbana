use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_service_manager::supervision::{Limits, Restart, Scope, Start, Stop};
use zirbana_service_manager::{Manager, Schedule, Service};

use super::fixtures::{property_list, service, services, sync};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::login_defaults(
    sync(),
    "/Users/dev/Library/LaunchAgents/example.sync.plist",
    "/Users/dev/.example/logs/example.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--watch"],"KeepAlive":{"SuccessfulExit":false},"ExitTimeOut":10,"WorkingDirectory":"/Users/dev/.example"})
)]
#[case::escaped_values_and_limits(
    Service {
        environment: [("QUERY", "a&b<c>d\"e'f"), ("CR", "a\rb"), ("PATH", "/opt/bin")].map(|(name, value)| (name.to_owned(), value.to_owned())).into(),
        working_directory: Some(PathBuf::from("/srv/sync")),
        limits: Limits { files: NonZero::new(4096), ..Limits::default() },
        restart: Restart::Always,
        stop: Stop { signal: None, within: Duration::new(1, 1_000) },
        ..service("sync", Scope::User, &["/opt/sync/sync", "--from", "a&b<c>", ""])
    },
    "/Users/dev/Library/LaunchAgents/example.sync.plist",
    "/Users/dev/.example/logs/example.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--from","a&b<c>",""],"EnvironmentVariables":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","PATH":"/opt/bin"},
        "KeepAlive":true,"ExitTimeOut":2,"WorkingDirectory":"/srv/sync","HardResourceLimits":{"NumberOfFiles":4096},"SoftResourceLimits":{"NumberOfFiles":4096}})
)]
#[case::system_service_of_another_user(
    Service {
        user: Some("backup".to_owned()),
        start: Start::Manual,
        restart: Restart::Never,
        environment: BTreeMap::new(),
        stop: Stop { signal: None, within: Duration::ZERO },
        ..service("sync", Scope::System, &["/opt/sync/sync"])
    },
    "/var/lib/example/services/example.sync.plist",
    "/var/lib/example/logs/example.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync"],"UserName":"backup","LimitLoadToSessionType":["System"],"ExitTimeOut":1,"WorkingDirectory":"/var/lib/example"})
)]
#[case::schedule_repeated_after_a_failed_run(
    Service { schedule: Some(Schedule::Interval(Duration::from_secs(23))), environment: BTreeMap::from([("PATH".to_owned(), "/opt/bin".to_owned())]), ..sync() },
    "/Users/dev/Library/LaunchAgents/example.sync.plist",
    "/Users/dev/.example/logs/example.sync.log",
    json!({"ProgramArguments":["/opt/sync/sync","--watch"],"RunAtLoad":false,"StartInterval":23,"KeepAlive":{"SuccessfulExit":false,"AfterInitialDemand":true},"ExitTimeOut":10,
        "EnvironmentVariables":{"PATH":"/opt/bin"}})
)]
fn launchd_reads_a_job_with_its_scope_arguments_limits_and_lifecycle(#[case] stated: Service, #[case] path: &str, #[case] log: &str, #[case] settings: Value) -> Result<(), Box<dyn Error>> {
    let mut want = json!({
        "Label":"example.sync", "RunAtLoad":true, "LimitLoadToSessionType":["Aqua","Background"], "StandardOutPath":log, "StandardErrorPath":log,
        "EnvironmentVariables":{"PATH":"/usr/bin:/bin:/usr/sbin:/sbin"},
    });
    want.as_object_mut().ok_or("expected a dictionary")?.extend(settings.as_object().ok_or("expected settings")?.clone());
    assert_eq!(property_list(&services(Manager::Launchd, Path::new("/Users/dev")).files(&stated)?, path)?, want);
    Ok(())
}
