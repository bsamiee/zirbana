use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_service_manager::supervision::{Limits, Restart, Scope, Start, Stop};
use zirbana_service_manager::{Manager, Schedule, Service};

use super::fixtures::{property_list, service, services};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::session_service(
    Service {
        environment: [("QUERY", "a&b<c>d\"e'f"), ("REGION", "west 1")].map(|(name, value)| (name.to_owned(), value.to_owned())).into(),
        working_directory: Some(PathBuf::from("/srv/sync")),
        limits: Limits { files: NonZero::new(4096), ..Limits::default() },
        background: true,
        stop: Stop { signal: None, within: Duration::new(1, 1_000) },
        ..service("sync", Scope::User, &["/opt/sync/sync", "--from", "a&b<c>", ""])
    },
    "/Users/dev/Library/LaunchAgents/example.sync.plist",
    json!({
        "Label": "example.sync",
        "ProgramArguments": ["/opt/sync/sync", "--from", "a&b<c>", ""],
        "EnvironmentVariables": {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "QUERY": "a&b<c>d\"e'f", "REGION": "west 1"},
        "WorkingDirectory": "/srv/sync",
        "RunAtLoad": true,
        "KeepAlive": {"SuccessfulExit": false},
        "ExitTimeOut": 2,
        "SoftResourceLimits": {"NumberOfFiles": 4096},
        "HardResourceLimits": {"NumberOfFiles": 4096},
        "LowPriorityIO": true,
        "Nice": 1,
        "LimitLoadToSessionType": ["Aqua", "Background"],
        "StandardOutPath": "/Users/dev/.example/logs/example.sync.log",
        "StandardErrorPath": "/Users/dev/.example/logs/example.sync.log",
    })
)]
#[case::system_job_on_a_schedule_loaded_by_hand(
    Service {
        schedule: Some(Schedule::Interval(Duration::from_secs(23))),
        user: Some("backup".to_owned()),
        start: Start::Manual,
        restart: Restart::Never,
        ..service("sync", Scope::System, &["/opt/sync/sync"])
    },
    "/var/lib/example/services/example.sync.plist",
    json!({
        "Label": "example.sync",
        "ProgramArguments": ["/opt/sync/sync"],
        "UserName": "backup",
        "RunAtLoad": false,
        "StartInterval": 23,
        "ExitTimeOut": 10,
        "LimitLoadToSessionType": ["System"],
        "StandardOutPath": "/var/lib/example/logs/example.sync.log",
        "StandardErrorPath": "/var/lib/example/logs/example.sync.log",
    })
)]
fn a_job_holds_all_its_service_states_and_nothing_else(#[case] stated: Service, #[case] path: &str, #[case] want: Value) -> Result<(), Box<dyn Error>> {
    assert_eq!(property_list(&services(Manager::Launchd, Path::new("/Users/dev")).files(&stated)?, path)?, want);
    Ok(())
}
