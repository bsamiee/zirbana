use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use croner::Cron;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use nonempty_collections::NEVec;
use proptest::collection::{btree_map, vec};
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Start, Stop};
use zirbana_service_manager::{Manager, Readiness, Schedule, Service, ServiceId};
use zirbana_ssh_tests::Container;

use super::fixtures::{PARALLEL, PREFIX, first, manager, sleeper};

// --- [FIXTURES] ------------------------------------------------------------------------

const SETTINGS: [(fn(Service) -> Service, &str); 9] = [
    (|service| service, "Type=exec\nRestart=no\nStartLimitIntervalUSec=0\nTimeoutStopUSec=10s\nUnitFileState=enabled"),
    (|service| Service { limits: Limits { memory: NonZero::new(1 << 30), ..service.limits }, ..service }, "MemoryMax=1073741824"),
    (|service| Service { limits: Limits { cpus: NonZero::new(2), ..service.limits }, ..service }, "CPUQuotaPerSecUSec=2s"),
    (|service| Service { limits: Limits { files: NonZero::new(4096), ..service.limits }, ..service }, "LimitNOFILE=4096\nLimitNOFILESoft=4096"),
    (|service| Service { id: ServiceId { scope: Scope::System, ..service.id }, user: Some("trial".to_owned()), ..service }, "User=trial"),
    (|service| Service { restart: Restart::OnFailure, ..service }, "Restart=on-failure\nRestartUSec=1s\nRestartSteps=5\nRestartMaxDelayUSec=32s"),
    (|service| Service { restart: Restart::Always, attempts: Attempts::Count(const { NonZero::new(5).unwrap() }), ..service }, "Restart=always\nStartLimitBurst=5\nStartLimitIntervalUSec=infinity"),
    (|service| Service { stop: Stop { signal: Some(Signal::Hup), within: Duration::new(1, 1_000) }, readiness: None, ..service }, "KillSignal=1\nTimeoutStopUSec=2s"),
    (|service| Service { background: true, ..service }, "Nice=1\nIOSchedulingClass=3"),
];

fn started() -> impl Strategy<Value = Service> {
    const TEXT: &str = r#"[ahx4é🦀 \t\n\r\x1b\\'"$%;#}{-]{0,8}"#;
    let names = select(vec!["PATH", "lower", "_Under9"]);
    let drawn = ("[a-z]{12}", [r#"[ahé🦀 \\'"$%;#}{-]{0,8}"#, "[ahé🦀 $%;#}{-]{0,8}"], select(Scope::ALL.to_vec()), vec(TEXT, 0..5), btree_map(names, TEXT, 0..3), option::of(vec(TEXT, 0..3)));
    drawn.prop_map(|(name, [folder, program], scope, arguments, environment, checked)| {
        const REPORT: &str = r#"/usr/bin/cat "/proc/$$/cmdline" > "$0"; exit"#;
        let program = format!("/tmp/example/{program}{name}.sh");
        let words = |fixed: [&str; 3], rest: Vec<String>| fixed.map(str::to_owned).into_iter().chain(rest).collect::<Vec<_>>();
        let runner = checked.map_or_else(Vec::new, |rest| iter::once(program.clone()).chain(words(["-c", REPORT, &format!("/tmp/example/{name}.report")], rest)).collect());
        Service {
            arguments: words(["-c", "while :; do /usr/bin/sleep 600; done", "sh"], arguments),
            program,
            environment: environment.into_iter().map(|(variable, value)| (variable.to_owned(), value)).collect(),
            working_directory: Some(PathBuf::from(format!("/tmp/example/{folder}{name}"))),
            readiness: Some(Readiness::Check { check: Check::Tcp(const { NonZero::new(22).unwrap() }), within: Duration::from_millis(90_125), runner }),
            id: ServiceId::new(format!("{PREFIX}{name}"), scope),
            ..
        }
    })
}

fn runner(service: &Service) -> &[String] { if let Some(Readiness::Check { runner, .. }) = &service.readiness { runner } else { &[] } }

fn words(received: &[u8]) -> Vec<String> { received.strip_suffix(b"\0").unwrap_or_default().split(|byte| *byte == 0).map(|word| String::from_utf8_lossy(word).into_owned()).collect() }

fn calendars() -> impl Strategy<Value = (Vec<String>, Option<&'static str>, i64)> {
    const SINCE: i64 = 1_672_531_200;
    let clocks = select(vec![("*", None), ("*", Some("Asia/Kolkata")), ("0", Some("Asia/Kolkata")), ("5,22", Some("Europe/Berlin")), ("9-17/4", Some("America/New_York"))]);
    let days = (select(vec!["*", "1", "15W", "1W", "L", "LW", "*/10", "28-31", "13,L"]), select(vec!["*", "2", "4-6", "1,7", "*/5"]), select(vec!["*", "MON", "6,0", "1-5", "5#2", "5L", "+5"]));
    let pattern = (select(vec!["0", "30", "*/20"]), select(vec!["0", "7", "*/15", "3,41"]), days, select(vec!["*", "*", "2028-2029", "2031,2033"]));
    (clocks, vec(pattern, 1..3), SINCE..SINCE + 1_461 * 86_400).prop_map(|((hour, zone), dates, base)| {
        (dates.into_iter().map(|(second, minute, (day, month, weekday), year)| format!("{second} {minute} {hour} {day} {month} {weekday} {year}")).collect(), zone, base)
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_process_receives_what_its_service_states_to_the_byte() -> Result<(), Box<dyn Error>> {
    const PLACES: &str = r#"while test $# -gt 0; do mkdir "$1" && ln -s /bin/sh "$2" || exit; shift 2; done"#;
    const RECEIVED: &str = r#"cat "/proc/$1/cmdline"; printf '\1'; cat "/proc/$1/environ"; printf '\1'; readlink -n "/proc/$1/cwd""#;
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let drawn = vec(started(), 4 * SETTINGS.len()).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let wanted = drawn.into_iter().zip(SETTINGS.into_iter().cycle()).map(|(service, (stating, shown))| (stating(service), shown)).collect::<Vec<_>>();
    services.machine.exec(shell(PLACES, wanted.iter().flat_map(|(service, _)| service.working_directory.clone().into_iter().chain([PathBuf::from(&service.program)]))), &[], Privilege::User).await?;
    let stated = wanted.iter().map(|(service, _)| service.clone()).collect::<Vec<_>>();
    services.reconcile(PREFIX, &stated, PARALLEL).await.map_err(first)?;

    let mut commands = BTreeMap::new();
    for scope in Scope::ALL {
        let installed = services.installed(PREFIX, scope).await.map_err(first)?;
        commands.extend(installed.into_iter().filter(|unit| unit.path == services.unit_path(&unit.service, Start::Login)).map(|unit| (unit.service, unit.command)));
    }
    for (service, settings) in &wanted {
        let Service { id, program, arguments, environment, working_directory, .. } = service;
        let manager = if id.scope == Scope::User { "--user" } else { "--system" };
        let shown = String::from_utf8(services.machine.exec(["systemctl", manager, "show", &format!("{}.service", id.name)], &[], Privilege::User).await?)?;
        let shown = shown.lines().collect::<BTreeSet<_>>();
        let checked = runner(service);
        let deadline = (!checked.is_empty()).then_some("TimeoutStartUSec=1min 40.125s");
        assert_eq!(settings.lines().chain(deadline).filter(|line| !shown.contains(line)).collect::<Vec<_>>(), [""; 0], "{service:?} is shown as {shown:#?}");

        let pid = shown.iter().find_map(|line| line.strip_prefix("MainPID=")).ok_or("systemd shows the main process")?;
        let received = services.machine.exec(shell(RECEIVED, [pid]), &[], Privilege::Root).await?;
        let [line, variables, folder]: [&[u8]; 3] = received.split(|byte| *byte == 1).collect::<Vec<_>>().try_into().map_err(|parts: Vec<_>| format!("{parts:?}"))?;
        let command = iter::once(program).chain(arguments).cloned().collect::<Vec<_>>();
        let environment = iter::chain([("PATH".to_owned(), Manager::Systemd.default_path().to_owned())], environment.clone()).collect::<BTreeMap<_, _>>();
        let held = words(variables);
        let variables = held.iter().filter_map(|variable| variable.split_once('=')).filter(|(name, _)| environment.contains_key(*name));
        let variables = variables.map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<BTreeMap<_, _>>();
        assert_eq!((words(line), variables, Some(PathBuf::from(str::from_utf8(folder)?))), (command.clone(), environment, working_directory.clone()), "{service:?}");

        let ready = if let [_, _, _, file, ..] = checked { services.machine.read(Path::new(file), Privilege::User).await?.map(|report| words(&report)) } else { None };
        assert_eq!(ready.unwrap_or_default(), checked, "{service:?} holds its dependents until its runner ends");
        assert_eq!(commands.get(id), Some(&Some(command.iter().chain(checked).cloned().collect())), "{service:?} is read back from its unit");
    }
    Ok(())
}

#[tokio::test]
async fn a_timer_elapses_at_the_times_its_patterns_state() -> Result<(), Box<dyn Error>> {
    const DRAWN: usize = 80;
    const TIMES: usize = 10;
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let drawn = vec(calendars(), DRAWN).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    for (patterns, place, second) in drawn {
        let zone = match place {
            Some(name) => {
                let rules = services.machine.read(&Path::new("/usr/share/zoneinfo").join(name), Privilege::User).await?.ok_or("the container holds the zone")?;
                Some(TimeZone::tzif(name, &rules)?)
            }
            None => None,
        };
        let base = Timestamp::from_second(second)?;
        let crons = patterns.iter().map(|pattern| pattern.parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
        let from = base.to_zoned_datetime(zone.clone().unwrap_or(TimeZone::UTC));
        let stated = crons.iter().flat_map(|cron| cron.iter_after(from.clone()).take(TIMES)).map(|time| time.timestamp()).sorted().dedup().take(TIMES).collect::<Vec<_>>();

        let schedule = Schedule::Calendar { patterns: NEVec::try_from_vec(crons).ok_or("a calendar has a pattern")?, zone };
        let export = Service { schedule: Some(schedule), restart: Restart::Never, ..sleeper("export", Scope::System, "0") };
        let files = services.files(&export)?;
        let Some(Entry::File(timer)) = files.get(&services.unit_path(&export.id, export.start).with_extension("timer")) else { return Err("a scheduled service has a timer".into()) };
        let events = str::from_utf8(timer)?.lines().filter_map(|line| line.strip_prefix("OnCalendar="));
        let command = ["systemd-analyze".to_owned(), "calendar".to_owned(), format!("--iterations={TIMES}"), format!("--base-time=@{second}")].into_iter().chain(events.map(str::to_owned));
        let listed = String::from_utf8(services.machine.exec(command, &[], Privilege::User).await?)?;
        let elapsed = listed.lines().filter_map(|line| match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [.., date, time, "UTC"] => Some(format!("{date}T{time}Z").parse::<Timestamp>()),
            _ => None,
        });
        let elapsed = elapsed.collect::<Result<BTreeSet<_>, _>>()?.into_iter().take(TIMES).collect::<Vec<_>>();
        assert_eq!(elapsed, stated, "{patterns:?} in {place:?} after {base}:\n{listed}");
    }
    Ok(())
}
