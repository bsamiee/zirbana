use core::{assert_matches, error::Error, iter, num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use croner::Cron;
use itertools::Itertools;
use jiff::{Timestamp, tz::TimeZone};
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use tokio::time::{sleep, timeout};
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Stop};
use zirbana_service_manager::units::{DropIn, KillMode, Limit, MountUnit, NotifyAccess, ServiceType, ServiceUnit, SliceUnit, TransientService, Unit, UnitName, UnitOptions, UnitType, Units};
use zirbana_service_manager::{ActiveState, ExecutedCommand, Execution, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceStatus, Timing, Trigger, UnitResult};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PARALLEL, manager, sleeper};
use crate::fixtures::{PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

fn started() -> impl Strategy<Value = Service> {
    const TEXT: &str = r#"[ahx4é🦀 \t\n\r\x1b\\'"$%;#}{-]{0,8}"#;
    let variables = btree_map(select(vec!["PATH", "lower", "_Under9"]), TEXT, 0..3);
    let drawn = ("[a-z]{12}", [r#"[ahé🦀 \\'"$%;#}{-]{0,8}"#, "[ahé🦀 $%;#}{-]{0,8}"], select(Scope::ALL.to_vec()), vec(TEXT, 0..5), variables);
    drawn.prop_map(|(name, [folder, program], scope, arguments, environment)| {
        let folder = format!("/tmp/example/{folder}{name}");
        let runner = vec!["/usr/bin/touch".to_owned(), format!("{folder}/ready")];
        let readiness = Readiness::Check { check: Check::Tcp(NonZero::<u16>::MIN), within: Duration::from_secs(100), runner };
        let (user, attempts) = match scope {
            Scope::User => (None, Attempts::Unlimited),
            Scope::System => (Some("trial".to_owned()), Attempts::Count(const { NonZero::new(5).unwrap() })),
        };
        Service {
            id: ServiceId::new(format!("{PREFIX}{name}"), scope),
            program: format!("/tmp/example/{program}{name}.sh"),
            arguments: ["-c", "while :; do /usr/bin/sleep 600; done", "sh"].map(str::to_owned).into_iter().chain(arguments).collect(),
            environment: environment.into_iter().map(|(variable, value)| (variable.to_owned(), value)).collect(),
            working_directory: Some(folder.into()),
            user,
            limits: Limits { memory: NonZero::new(1 << 30), cpus: NonZero::new(2), files: NonZero::new(4096) },
            background: true,
            trigger: Trigger::Continuous { restart: Restart::Always, attempts, readiness: Some(readiness), .. },
            stop: Stop { signal: Some(Signal::Hup), within: Duration::ZERO },
            ..
        }
    })
}

fn script(line: &str) -> NEVec<String> { nev!["/bin/sh".to_owned(), "-c".to_owned(), line.to_owned()] }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn units_run_as_declared_until_somebody_overrides_them_and_leave_nothing_behind() -> Result<(), Box<dyn Error>> {
    const SETTINGS: &str = "Type=notify\nKillMode=process\nDelegate=yes\nTasksMax=infinity\nSlice=example.slice\nStartLimitIntervalUSec=0\nUnitFileState=enabled";
    const OVERRIDE: &str = r#"mkdir -p "${1%/*}" && printf '[Service]\nNice=5\n' > "$1" && systemctl daemon-reload"#;
    const FAIL: &str = "systemctl kill --signal=KILL example.service && until systemctl is-failed --quiet example.service; do sleep 0.1; done";
    let (container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let units = Units::connect(&machine, Scope::System).await?;
    let slice = Unit { definition: SliceUnit { name: "example".to_owned(), memory_max: Some(Limit::At(const { NonZero::new(1 << 30).unwrap() })), .. }.into(), .. };
    let program = ServiceUnit {
        name: "example".to_owned(),
        r#type: ServiceType::Notify,
        exec_start: vec![script(r#"printf %s "$SHARE" > /tmp/share && systemd-notify --ready && exec sleep 600"#).into()],
        notify_access: Some(NotifyAccess::All),
        environment: [("SHARE".to_owned(), r#"50% of "$HOME" \ é"#.to_owned())].into(),
        kill_mode: Some(KillMode::Process),
        delegate: Some(true),
        tasks_max: Some(Limit::Infinity),
        slice: Some(slice.name()),
        ..
    };
    let options = UnitOptions { start_limit_interval: Some(Limit::At(Duration::ZERO)), .. };
    let declared = [slice, Unit { definition: program.into(), options, wanted_by: [UnitName::new("multi-user", UnitType::Target)].into() }];
    let name = UnitName::new("example", UnitType::Service);
    units.install(&declared).await?;
    units.start([&name]).await?;
    assert!(units.are_installed(&declared).await?);
    assert_eq!(container.exec(&["cat", "/tmp/share"])?, r#"50% of "$HOME" \ é"#);
    let shown = container.exec(&["systemctl", "show", "example.service"])?;
    let shown = shown.lines().collect::<BTreeSet<_>>();
    assert_eq!(SETTINGS.lines().filter(|line| !shown.contains(line)).collect::<Vec<_>>(), [""; 0], "{shown:#?}");

    container.exec(&["sh", "-c", OVERRIDE, "sh", "/etc/systemd/system/service.d/nice.conf"])?;
    let running = units.status(&name).await?;
    assert_eq!((units.are_installed(&declared).await?, running.drop_ins), (true, Vec::new()), "settings for every service override none");
    assert_matches!(running.memory_bytes, Some(1..));

    let foreign = "/etc/systemd/system/example.service.d/nice.conf";
    container.exec(&["sh", "-c", OVERRIDE, "sh", foreign])?;
    assert!(!units.are_installed(&declared).await?);
    assert_matches!(units.install(&declared).await, Err(ServiceError::NotLoaded { unit, overrides, .. }) if unit == name.to_string() && overrides == [PathBuf::from(foreign)]);
    container.exec(&["rm", "-r", "/etc/systemd/system/example.service.d"])?;
    container.exec(&["sh", "-c", FAIL])?;

    units.remove(&declared).await?;
    assert_eq!(units.status(&name).await?, ServiceStatus::default());
    assert_eq!(container.exec(&["find", "/etc/systemd/system", "-name", "example.*"])?, "");
    Ok(())
}

#[tokio::test]
async fn a_unit_of_a_package_takes_a_disk_it_waits_for_and_restarts_without_what_requires_it() -> Result<(), Box<dyn Error>> {
    const PACKAGED: &str = r"
        cd /usr/lib/systemd/system
        printf '[Service]\nExecStart=/usr/bin/sleep 600\n[Install]\nWantedBy=multi-user.target\n' > base.service
        printf '[Unit]\nRequires=base.service\nAfter=base.service\n[Service]\nExecStart=/usr/bin/sleep 600\n' > server.service
        systemctl daemon-reload";
    let (container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let units = Units::connect(&machine, Scope::System).await?;
    let [base, server] = ["base", "server"].map(|name| UnitName::new(name, UnitType::Service));
    container.exec(&["sh", "-ec", PACKAGED])?;
    units.enable([&base]).await?;
    assert_matches!(units.enable([&server]).await, Err(ServiceError::Bus { .. }), "its package says nowhere what starts it");
    let command = nev!["/usr/bin/sleep".to_owned(), "700".to_owned()];
    let waiting = UnitOptions { requires_mounts_for: ["/srv/a disk".into()].into(), .. };
    units.override_units("example", &[DropIn { unit: base.clone(), options: waiting, exec_start: Some(command.into()), .. }]).await?;
    units.start([&server]).await?;
    let mounts = ["busctl", "--json=short", "get-property", "org.freedesktop.systemd1", "/org/freedesktop/systemd1/unit/base_2eservice", "org.freedesktop.systemd1.Unit", "RequiresMountsFor"];
    assert_eq!((container.exec(&mounts)?.as_str(), units.status(&base).await?.enabled), (r#"{"type":"as","data":["/srv/a disk"]}"#, Some(true)));

    let before = [units.status(&base).await?.process, units.status(&server).await?.process];
    units.restart_alone(&base).await?;
    let after = [units.status(&base).await?.process, units.status(&server).await?.process];
    assert_eq!((before[0] == after[0], before[1] == after[1]), (false, true), "{before:?}, then {after:?}");
    units.override_units("example", &[DropIn { unit: base, .. }]).await?;
    assert_eq!(container.exec(&["systemctl", "show", "--value", "--property=DropInPaths", "base.service"])?, "");
    Ok(())
}

#[tokio::test]
async fn a_mount_unit_takes_its_name_from_any_path() -> Result<(), Box<dyn Error>> {
    const PATH: &str = "/srv/my data-é";
    let (container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let units = Units::connect(&machine, Scope::System).await?;
    let mount = Unit { definition: MountUnit { what: "tmpfs".to_owned(), r#where: PATH.into(), r#type: Some("tmpfs".to_owned()), .. }.into(), .. };
    let (name, declared) = (mount.name(), [mount]);
    units.install(&declared).await?;
    units.start(&declared).await?;
    container.exec(&["mountpoint", PATH])?;
    assert_eq!(units.status(&name).await?.active, Some(ActiveState::Active));
    units.remove(&declared).await?;
    assert_eq!(units.status(&name).await?, ServiceStatus::default(), "nothing is mounted there");
    Ok(())
}

#[tokio::test]
async fn a_transient_service_runs_its_commands_once_and_tells_how_each_ended() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let units = Units::connect(&machine, Scope::System).await?;
    let update = TransientService {
        name: "update".to_owned(),
        exec_start: nev![script("echo first >> /tmp/steps"), script("exit 3"), script("echo third >> /tmp/steps")],
        exec_stop_post: vec![script(r#"echo "$REASON" >> /tmp/steps"#)],
        environment: [("REASON".to_owned(), "after".to_owned())].into(),
        ..
    };
    let name = UnitName::new(&update.name, UnitType::Service);
    let ended = async || loop {
        match units.execution(&name).await? {
            Some(execution) if !execution.is_running => break Ok::<_, ServiceError>(execution),
            Some(_) | None => sleep(Duration::from_millis(50)).await,
        }
    };
    let exits = [Some(ExitStatus::Exited(0)), Some(ExitStatus::Exited(3)), None];
    let commands = iter::zip(&update.exec_start, exits).map(|(command, exit)| ExecutedCommand { command: command.iter().cloned().collect(), exit }).collect();
    let want = Execution { is_running: false, result: UnitResult::ExitCode, commands };
    units.run(&update).await?;
    assert_eq!(timeout(Duration::from_secs(20), ended()).await??, want);
    units.run(&update).await?;
    assert_eq!(timeout(Duration::from_secs(20), ended()).await??, want);
    assert_eq!(container.exec(&["cat", "/tmp/steps"])?, "first\nafter");
    units.unload(&name).await?;
    assert_eq!(units.execution(&name).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_process_receives_what_its_service_states_to_the_byte() -> Result<(), Box<dyn Error>> {
    const SETTINGS: &str = "Type=exec\nMemoryMax=1073741824\nCPUQuotaPerSecUSec=2s\nLimitNOFILE=4096\nNice=1\nIOSchedulingClass=3\nUnitFileState=enabled
KillSignal=1\nTimeoutStartUSec=1min 50s\nTimeoutStopUSec=1us\nRestart=always\nRestartUSec=1s\nRestartSteps=5\nRestartMaxDelayUSec=32s";
    const PLACES: &str = r#"while test $# -gt 0; do mkdir "$1" && ln -s /bin/sh "$2" || exit; shift 2; done"#;
    const RECEIVED: &str = r#"cd "/proc/$1" && test -e cwd/ready && cat cmdline && printf '\1' && cat environ && printf '\1' && readlink -n cwd"#;
    let (_container, client) = Container::start().await?;
    let mut services = manager(Machine::from(client)).await?;
    services.user.state = PathBuf::from(r"/tmp/example/st[a]te* 5%\d");
    let wanted = vec(started(), 36).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let places = wanted.iter().flat_map(|service| service.working_directory.clone().into_iter().chain([PathBuf::from(&service.program)]));
    services.machine.exec(shell(PLACES).args(places)).await?;
    services.reconcile(PREFIX, &wanted, |_| true, PARALLEL).await.map_err(first)?;
    for Service { id, program, arguments, environment, working_directory, .. } in wanted {
        let (manager, own) = match id.scope {
            Scope::User => ("--user", "StartLimitIntervalUSec=0"),
            Scope::System => ("--system", "User=trial\nWants=network-online.target\nStartLimitBurst=5\nStartLimitIntervalUSec=infinity"),
        };
        let unit = format!("{}.service", id.name);
        let shown = String::from_utf8(services.machine.exec(["systemctl", manager, "show", &unit]).await?)?;
        let shown = shown.lines().collect::<BTreeSet<_>>();
        let absent = iter::chain(SETTINGS.lines(), own.lines()).filter(|line| !shown.contains(line)).collect::<Vec<_>>();
        assert_eq!(absent, [""; 0], "{id} is shown as {shown:#?}");
        let pid = shown.iter().find_map(|line| line.strip_prefix("MainPID=")).ok_or("systemd shows the main process")?;
        let received = String::from_utf8(services.machine.root().exec(shell(RECEIVED).args([pid])).await?)?;
        let [line, variables, folder] = received.split('\x01').collect_array().ok_or("a command, its variables and its folder")?;
        let received_variables = variables.split_terminator('\0').collect::<BTreeSet<_>>();
        let missing = environment.iter().map(|(name, value)| format!("{name}={value}")).filter(|expected| !received_variables.contains(expected.as_str())).collect::<Vec<_>>();
        let command = iter::once(&program).chain(&arguments).map(String::as_str).collect::<Vec<_>>();
        assert_eq!((line.split_terminator('\0').collect::<Vec<_>>(), missing, Some(PathBuf::from(folder))), (command, Vec::new(), working_directory), "{id}");
    }
    Ok(())
}

#[tokio::test]
async fn a_timer_elapses_at_the_times_its_patterns_state() -> Result<(), Box<dyn Error>> {
    const PATTERN: &str = r"(0|30|\*/20) (0|7|\*/15|3,41) HOUR (\*|1|15W|28W|L|LW|\*/10|28-31|13,L) (\*|2|4-6|1,7|\*/5) (\*|MON|6,0|1-5|5#2|5L|\+5) (\*|2028-2029|2031,2033)";
    const TIMES: usize = 10;
    const SINCE: i64 = 1_672_531_200;
    let soonest = |times: BTreeSet<Timestamp>| times.into_iter().take(TIMES).collect::<Vec<_>>();
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let clocks = select(vec![("*", "UTC"), ("0", "Asia/Kolkata"), ("5,22", "Europe/Berlin"), ("9-17/4", "America/New_York")]);
    let calendars = vec((clocks, vec(PATTERN, 1..3), SINCE..SINCE + 1_461 * 86_400), 60);
    let drawn = calendars.new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    for ((hour, place), patterns, second) in drawn {
        let rules = services.machine.read(&Path::new("/usr/share/zoneinfo").join(place)).await?.ok_or("the container holds the zone")?;
        let (zone, base) = (TimeZone::tzif(place, &rules)?, Timestamp::from_second(second)?);
        let crons = patterns.iter().map(|pattern| pattern.replace("HOUR", hour).parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
        let from = base.to_zoned_datetime(zone.clone());
        let expected = crons.iter().flat_map(|cron| cron.iter_after(from.clone()).take(TIMES)).map(|time| time.timestamp()).collect();
        let schedule = Schedule { timing: Timing::Calendar { patterns: NEVec::try_from_vec(crons).ok_or("a calendar has a pattern")?, zone: Some(zone) }, ..HOURLY };
        let export = Service { trigger: Trigger::Schedule { schedule, .. }, ..sleeper("export", Scope::System, "0") };
        let written = services.files(&export)?.into_values().filter_map(|entry| if let Entry::File(bytes) = entry { Some(bytes) } else { None });
        let units = String::from_utf8(written.collect::<Vec<_>>().concat())?;
        let command = ["systemd-analyze", "calendar", &format!("--iterations={TIMES}"), &format!("--base-time=@{second}")].map(str::to_owned);
        let events = units.lines().filter_map(|line| line.strip_prefix("OnCalendar=")).map(str::to_owned);
        let listed = String::from_utf8(services.machine.exec(command.into_iter().chain(events)).await?)?;
        let times = listed.lines().filter_map(|line| line.strip_suffix(" UTC")?.rsplitn(3, ' ').collect_tuple());
        let elapsed = times.filter_map(|(time, date, _)| format!("{date}T{time}Z").parse().ok()).collect();
        assert_eq!(soonest(elapsed), soonest(expected), "{patterns:?} at {hour} in {place} after {base}:\n{listed}");
    }
    Ok(())
}
