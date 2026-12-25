use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::nev;
use rstest::rstest;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Start, Stop};
use zirbana_service_manager::{Field, Manager, Readiness, Service, ServiceError};

use super::fixtures::{home, sections, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const PATH: &str = "PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\"\n";

fn directive(service: &Service, home: &str, key: &str) -> Result<String, Box<dyn Error>> {
    let services = services(Manager::Systemd, Path::new(home));
    let text = unit(&services.files(service)?, &services.unit_path(&service.id, service.start))?;
    Ok(text.lines().find(|line| line.split_once('=').is_some_and(|(name, _)| name == key)).ok_or("the unit lacks the directive")?.to_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::login_defaults(
    sync(),
    "/home/dev/.config/systemd/user/example.sync.service",
    "/home/dev/.example",
    PATH,
    &["StartLimitIntervalSec=0"],
    &[r#"ExecStart=:"/opt/sync/sync" "--watch""#, "Restart=on-failure", "RestartMaxDelaySec=32s", "RestartSec=1s", "RestartSteps=5", "TimeoutStopSec=10s", "Type=exec",
        "WorkingDirectory=/home/dev/.example"],
    &["WantedBy=default.target"],
)]
#[case::system_service_with_limits_and_order(
    Service {
        environment: BTreeMap::from([("LOG".to_owned(), "warn".to_owned())]),
        working_directory: Some(PathBuf::from("/srv/sync")),
        user: Some("backup".to_owned()),
        limits: Limits { memory: NonZero::new(1 << 30), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: BTreeSet::from(["example.net".to_owned()]),
        restart: Restart::Always,
        attempts: Attempts::Count(const { NonZero::new(5).unwrap() }),
        readiness: Some(Readiness::Notify { within: Duration::from_mins(1) }),
        stop: Stop { signal: Some(Signal::Hup), within: Duration::from_secs(45) },
        ..service("sync", Scope::System, &["/opt/sync/sync", "--watch"])
    },
    "/etc/systemd/system/example.sync.service",
    "/var/lib/example",
    "LOG=\"warn\"\nPATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\"\n",
    &["After=example.net.service", "After=network-online.target", "StartLimitBurst=5", "StartLimitIntervalSec=infinity", "Wants=example.net.service", "Wants=network-online.target"],
    &["CPUQuota=200%", r#"ExecStart=:"/opt/sync/sync" "--watch""#, "KillSignal=SIGHUP", "LimitNOFILE=4096", "MemoryMax=1073741824", "Restart=always", "RestartMaxDelaySec=32s",
        "RestartSec=1s", "RestartSteps=5", "TimeoutStartSec=1m", "TimeoutStopSec=45s", "Type=notify", "User=backup", "WorkingDirectory=/srv/sync"],
    &["WantedBy=multi-user.target"],
)]
#[case::manual_service(
    Service { start: Start::Manual, restart: Restart::Never, stop: Stop { signal: None, within: Duration::new(1, 1_000) }, ..sync() },
    "/home/dev/.config/systemd/user/example.sync.service",
    "/home/dev/.example",
    PATH,
    &["StartLimitIntervalSec=0"],
    &[r#"ExecStart=:"/opt/sync/sync" "--watch""#, "Restart=no", "TimeoutStopSec=1s 1µs", "Type=exec", "WorkingDirectory=/home/dev/.example"],
    &[],
)]
fn systemd_reads_each_setting_in_its_own_section(
    #[case] stated: Service,
    #[case] path: &str,
    #[case] state: &str,
    #[case] variables: &str,
    #[case] requirements: &[&str],
    #[case] execution: &[&str],
    #[case] enrollment: &[&str],
) -> Result<(), Box<dyn Error>> {
    let files = services(Manager::Systemd, Path::new(home(Manager::Systemd))).files(&stated)?;
    let environment = Path::new(state).join("services/example.sync.env");
    let link = files.iter().find_map(|(link, entry)| if let Entry::Link(target) = entry { Some((link.to_str()?, target.as_path())) } else { None });
    let target = enrollment.first().and_then(|line| line.strip_prefix("WantedBy="));
    let wanted = target.map(|target| path.replace("/example.sync.service", &format!("/{target}.wants/example.sync.service")));
    assert_eq!(link, wanted.as_deref().map(|wants| (wants, Path::new(path))), "a started unit is enabled by its link");
    assert_eq!(unit(&files, &environment)?.as_str(), variables);
    let held = format!("EnvironmentFile={}", environment.display());
    let mut execution = [held.as_str(), "StandardError=journal", "StandardOutput=journal"].into_iter().chain(execution.iter().copied()).collect::<Vec<_>>();
    execution.sort_unstable();
    let install = (!enrollment.is_empty()).then(|| ("Install", enrollment.to_vec()));
    let written = unit(&files, Path::new(path))?;
    assert_eq!(sections(&written)?, [("Unit", requirements.to_vec()), ("Service", execution)].into_iter().chain(install).collect(), "{written}");
    Ok(())
}

#[rstest]
#[case::arguments(
    service("sync", Scope::User, &["/opt/sync/sync", "AZaz09_./:@+,=-", "two words", "say\"hi\"", "a\\b", "$HOME", "100%", "", ";", "first\nsecond\rthird", "a\\nb"]),
    "/home/dev",
    r#"ExecStart=:"/opt/sync/sync" "AZaz09_./:@+,=-" "two words" "say\"hi\"" "a\\b" "$HOME" "100%%" "" ";" "first\nsecond\rthird" "a\\nb""#
)]
#[case::program_of_a_space_a_dollar_and_a_percent(service("sync", Scope::User, &["/opt/my $dir/sync%1", "--watch"]), "/home/dev", r#"ExecStart=:"/opt/my $dir/sync%%1" "--watch""#)]
#[case::folder_ending_in_an_escaped_backslash(Service { working_directory: Some(PathBuf::from(r"/srv/100% a\\")), ..sync() }, "/home/dev", r"WorkingDirectory=/srv/100%% a\\")]
#[case::home_of_a_pattern(sync(), "/home/ops[1]*", r"EnvironmentFile=/home/ops\[1]\*/.example/services/example.sync.env")]
#[case::stop_at_once(Service { stop: Stop { signal: None, within: Duration::ZERO }, ..sync() }, "/home/dev", "TimeoutStopSec=1µs")]
#[case::stop_without_end(Service { stop: Stop { signal: None, within: Duration::MAX }, ..sync() }, "/home/dev", "TimeoutStopSec=2562047788h 54s 775ms 807µs")]
#[case::home_of_a_percent(sync(), "/home/ops%1", "EnvironmentFile=/home/ops%%1/.example/services/example.sync.env")]
fn each_value_is_written_as_systemd_reads_it(#[case] stated: Service, #[case] home: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let key = want.split_once('=').ok_or("a directive has a key")?.0;
    assert_eq!(directive(&stated, home, key)?, want);
    Ok(())
}

#[test]
fn a_runner_performs_the_check_after_each_start_within_one_deadline() -> Result<(), Box<dyn Error>> {
    let runner = ["/opt/example/current/example", "ready", r#"{"exec":["test","-e","/run/100% $up"]}"#].map(str::to_owned);
    let check = Check::Command(nev!["test".to_owned(), "-e".to_owned(), "/run/100% $up".to_owned()]);
    let stated = Service {
        readiness: Some(Readiness::Check { check, within: Duration::from_millis(90_125), runner: runner.into() }),
        stop: Stop { signal: None, within: Duration::from_secs(2) },
        ..service("sync", Scope::System, &["/opt/sync/sync"])
    };
    let written = |key| directive(&stated, "/home/dev", key);
    assert_eq!(written("ExecStartPost")?, r#"ExecStartPost=:"/opt/example/current/example" "ready" "{\"exec\":[\"test\",\"-e\",\"/run/100%% $up\"]}""#);
    assert_eq!((written("Type")?, written("TimeoutStartSec")?), ("Type=exec".to_owned(), "TimeoutStartSec=1m 32s 125ms".to_owned()), "the check and the stop both fit the start deadline");
    Ok(())
}

#[rstest]
#[case::line_break("/srv/a\nExecStartPre=/bin/false")]
#[case::carriage_return("/srv/a\rb")]
#[case::trailing_backslash("/srv/a\\")]
#[case::trailing_space("/srv/a ")]
fn a_folder_no_unit_line_can_hold_is_refused(#[case] folder: &str) {
    let stated = Service { working_directory: Some(PathBuf::from(folder)), ..sync() };
    let refused = services(Manager::Systemd, Path::new("/home/dev")).files(&stated);
    assert_matches!(refused, Err(ServiceError::Unsupported { field: Field::Text, manager: Manager::Systemd, found, .. }) if found == folder);
}

#[test]
fn each_variable_is_a_line_of_its_environment_file_in_byte_order_of_names() -> Result<(), Box<dyn Error>> {
    let variables = [("PATH", "/opt/my bin"), ("lower", ""), ("Zed", "AZaz09_./:@+,=-"), ("_under", "say \"hi\" a\\b $HOME 100%"), ("CR", "x\ny\rz")];
    let stated = Service { environment: variables.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..sync() };
    let files = services(Manager::Systemd, Path::new("/home/dev")).files(&stated)?;
    let want = concat!("CR=\"x\ny\rz\"\n", "PATH=\"/opt/my bin\"\n", "Zed=\"AZaz09_./:@+,=-\"\n", r#"_under="say \"hi\" a\\b $HOME 100%""#, "\n", "lower=\"\"\n");
    assert_eq!(unit(&files, Path::new("/home/dev/.example/services/example.sync.env"))?, want);
    Ok(())
}
