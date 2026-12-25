use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::{Path, PathBuf};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_service_manager::supervision::{Limits, Period, Scope, Start, Stop};
use zirbana_service_manager::{Manager, Schedule, Service, Timing};

use super::fixtures::{property_list, service, services};

// --- [VALUES] --------------------------------------------------------------------------

const WEEKLY: Period = Period::from_mins(NonZero::new(7 * 24 * 60).unwrap()).unwrap();

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::session_service(
    Service {
        environment: [("QUERY".to_owned(), "a&b<c>d\"e'f".to_owned())].into(),
        working_directory: Some(PathBuf::from("/srv/sync")),
        limits: Limits { files: NonZero::new(4096), ..Limits::default() },
        background: true,
        stop: Stop { signal: None, within: Duration::new(1, 1_000) },
        ..service("sync", Scope::User, &["/opt/sync/sync", "a&b<c>", ""])
    },
    "/Users/dev/Library/LaunchAgents/example.sync.plist",
    json!({
        "Label": "example.sync", "ProgramArguments": ["/opt/sync/sync", "a&b<c>", ""], "WorkingDirectory": "/srv/sync",
        "EnvironmentVariables": {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "QUERY": "a&b<c>d\"e'f"},
        "RunAtLoad": true, "KeepAlive": {"SuccessfulExit": false}, "ExitTimeOut": 2, "LimitLoadToSessionType": ["Aqua", "Background"],
        "SoftResourceLimits": {"NumberOfFiles": 4096}, "HardResourceLimits": {"NumberOfFiles": 4096}, "LowPriorityIO": true, "Nice": 1,
        "StandardOutPath": "/Users/dev/.example/logs/example.sync.log", "StandardErrorPath": "/Users/dev/.example/logs/example.sync.log",
    })
)]
#[case::system_job_on_a_schedule_loaded_by_hand(
    Service {
        schedule: Some(Schedule { timing: Timing::Interval(WEEKLY), within: Duration::from_millis(1_500) }),
        user: Some("backup".to_owned()),
        start: Start::Manual,
        stop: Stop { signal: None, within: Duration::ZERO },
        ..service("sync", Scope::System, &["/opt/sync/sync"])
    },
    "/var/lib/example/services/example.sync.plist",
    json!({
        "Label": "example.sync", "UserName": "backup", "RunAtLoad": false, "StartCalendarInterval": [{ "Weekday": 6, "Hour": 19, "Minute": 41 }],
        "ProgramArguments": ["/usr/bin/perl", "-e", "alarm shift; exec { $ARGV[0] } @ARGV or die $!", "2", "/opt/sync/sync"],
        "KeepAlive": {"SuccessfulExit": false, "AfterInitialDemand": true}, "ExitTimeOut": 1, "LimitLoadToSessionType": ["System"],
        "StandardOutPath": "/var/lib/example/logs/example.sync.log", "StandardErrorPath": "/var/lib/example/logs/example.sync.log",
    })
)]
fn a_job_holds_all_its_service_states_and_nothing_else(#[case] stated: Service, #[case] path: &str, #[case] want: Value) -> Result<(), Box<dyn Error>> {
    assert_eq!(property_list(&services(Manager::Launchd, Path::new("/Users/dev")).files(&stated)?, path)?, want);
    Ok(())
}
