use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::{Path, PathBuf};

use nonempty_collections::nev;
use rstest::rstest;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Start, Stop};
use zirbana_service_manager::{Field, Manager, Readiness, Schedule, Service, ServiceError};

use super::fixtures::{home, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const SERVICE: &str = r#"[Unit]
After=example.net.service
Wants=example.net.service
StartLimitBurst=5
StartLimitIntervalSec=infinity

[Service]
Type=notify
TimeoutStartSec=60
ExecStart=:/opt/sync/sync --watch "50%% of $HOME"
EnvironmentFile=/var/lib/example/services/example.sync.env
WorkingDirectory=/srv/sync
User=backup
MemoryMax=1073741824
CPUQuota=200%
LimitNOFILE=4096
StandardOutput=journal
StandardError=journal
Restart=always
RestartSec=1s
RestartSteps=5
RestartMaxDelaySec=32s
KillSignal=SIGHUP
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target
"#;

const RUN: &str = "[Unit]
StartLimitIntervalSec=0

[Service]
Type=oneshot
ExecStart=:/opt/sync/sync
Nice=1
IOSchedulingClass=idle
StandardOutput=journal
StandardError=journal
Restart=no
TimeoutStopSec=10
";

const TIMER: &str = "[Timer]
OnActiveSec=23000001us
OnUnitActiveSec=23000001us
AccuracySec=1us
";

fn running(program: &str) -> Service { Service { program: program.to_owned(), ..sync() } }

fn within(folder: &str) -> Service { Service { working_directory: Some(PathBuf::from(folder)), ..sync() } }

fn with_variable(name: &str, value: &str) -> Service { Service { environment: [(name.to_owned(), value.to_owned())].into(), ..sync() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::service(
    Service {
        environment: [("LOG".to_owned(), "warn, \"loud\"".to_owned())].into(),
        working_directory: Some(PathBuf::from("/srv/sync")),
        user: Some("backup".to_owned()),
        limits: Limits { memory: NonZero::new(1 << 30), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: ["example.net".to_owned()].into(),
        restart: Restart::Always,
        attempts: Attempts::Count(const { NonZero::new(5).unwrap() }),
        readiness: Some(Readiness::Notify { within: Duration::from_mins(1) }),
        stop: Stop { signal: Some(Signal::Hup), within: Duration::from_secs(45) },
        ..service("sync", Scope::System, &["/opt/sync/sync", "--watch", "50% of $HOME"])
    },
    &[
        ("/etc/systemd/system/example.sync.service", SERVICE),
        ("/var/lib/example/services/example.sync.env", "LOG=\"warn, \\\"loud\\\"\"\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n"),
    ],
    Some(("/etc/systemd/system/multi-user.target.wants/example.sync.service", "/etc/systemd/system/example.sync.service"))
)]
#[case::timer_started_by_hand(
    Service { schedule: Some(Schedule::Interval(Duration::new(23, 1_000))), background: true, restart: Restart::Never, start: Start::Manual, ..service("sync", Scope::User, &["/opt/sync/sync"]) },
    &[("/home/dev/.config/systemd/user/example.sync.service", RUN), ("/home/dev/.config/systemd/user/example.sync.timer", TIMER)],
    None
)]
fn a_service_is_written_as_these_files_and_no_other(#[case] stated: Service, #[case] texts: &[(&str, &str)], #[case] link: Option<(&str, &str)>) -> Result<(), Box<dyn Error>> {
    let files = services(Manager::Systemd, Path::new(home(Manager::Systemd))).files(&stated)?;
    let links = link.map(|(path, unit)| (PathBuf::from(path), Entry::Link(PathBuf::from(unit))));
    assert_eq!(files, texts.iter().map(|&(path, text)| (PathBuf::from(path), Entry::File(text.into()))).chain(links).collect());
    Ok(())
}

#[rstest]
#[case::program(running("/opt/sync\0/sync"))]
#[case::argument(service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]))]
#[case::value_of_a_variable(with_variable("LOG", "a\0b"))]
#[case::name_of_a_variable(with_variable("LOG=a", "b"))]
fn what_no_process_can_receive_is_refused(#[case] stated: Service, #[values(Manager::Launchd, Manager::Systemd)] manager: Manager) {
    assert_matches!(services(manager, Path::new(home(manager))).files(&stated), Err(ServiceError::Unsupported { field: Field::Text, .. }));
}

#[rstest]
#[case::folder_of_two_lines(within("/srv/a\nExecStartPre=/bin/false"), "/srv/a\nExecStartPre=/bin/false")]
#[case::folder_with_a_carriage_return(within("/srv/a\rb"), "/srv/a\rb")]
#[case::folder_that_continues_its_line(within("/srv/a\\\\\\"), "/srv/a\\\\\\")]
#[case::user_of_two_lines(Service { user: Some("backup\nNice=-20".to_owned()), ..sync() }, "backup\nNice=-20")]
#[case::program_below_no_root(running("bin/sync"), "bin/sync")]
#[case::program_read_as_a_prefix(running("-/opt/sync/sync"), "-/opt/sync/sync")]
#[case::program_of_a_quoted_name(running("/opt/o'brien/sync"), "/opt/o'brien/sync")]
#[case::runner_read_as_a_prefix(
    Service { readiness: Some(Readiness::Check { check: Check::Command(nev!["true".to_owned()]), within: Duration::from_secs(1), runner: vec!["+/opt/ready".to_owned()] }), ..sync() },
    "+/opt/ready"
)]
#[case::name_of_a_variable_it_ignores(with_variable("app.port", "80"), "app.port")]
fn what_systemd_would_read_as_something_else_is_refused(#[case] stated: Service, #[case] text: &str) {
    let refused = services(Manager::Systemd, Path::new(home(Manager::Systemd))).files(&stated);
    assert_matches!(refused, Err(ServiceError::Unsupported { field: Field::Text, found, .. }) if found == text);
}

#[test]
fn a_folder_that_ends_in_a_blank_is_never_written_where_systemd_strips_it() -> Result<(), Box<dyn Error>> {
    let services = services(Manager::Systemd, Path::new(home(Manager::Systemd)));
    let stated = within("/srv/my folder ");
    let written = services.files(&stated).ok().map(|files| unit(&files, &services.unit_path(&stated.id, stated.start))).transpose()?;
    assert!(written.as_deref().is_none_or(|text| !text.contains("my folder \n")), "{written:?}");
    Ok(())
}
