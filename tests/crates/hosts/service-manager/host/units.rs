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
use proptest::prelude::*;
use proptest::sample::select;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Stop};
use zirbana_service_manager::{Manager, Readiness, Schedule, Service, ServiceId, Timing};
use zirbana_ssh_tests::Container;

use super::fixtures::{HOURLY, PARALLEL, PREFIX, first, manager, sleeper};

// --- [FIXTURES] ------------------------------------------------------------------------

const USER: &str = "Type=exec\nRestart=no\nStartLimitIntervalUSec=0\nTimeoutStartUSec=1min 50s\nTimeoutStopUSec=10s\nUnitFileState=enabled";

const SYSTEM: &str = "User=trial\nMemoryMax=1073741824\nCPUQuotaPerSecUSec=2s\nLimitNOFILE=4096\nNice=1\nIOSchedulingClass=3\nWants=network-online.target\nKillSignal=1\nTimeoutStartUSec=1min 50s
TimeoutStopUSec=1us\nRestart=always\nRestartUSec=1s\nRestartSteps=5\nRestartMaxDelayUSec=32s\nStartLimitBurst=5\nStartLimitIntervalUSec=infinity";

fn started() -> impl Strategy<Value = Service> {
    const TEXT: &str = r#"[ahx4é🦀 \t\n\r\x1b\\'"$%;#}{-]{0,8}"#;
    let variables = btree_map(select(vec!["PATH", "lower", "_Under9"]), TEXT, 0..3);
    let drawn = ("[a-z]{12}", [TEXT, r#"[ahé🦀 \\'"$%;#}{-]{0,8}"#, "[ahé🦀 $%;#}{-]{0,8}"], select(Scope::ALL.to_vec()), vec(TEXT, 0..5), variables);
    drawn.prop_map(|(name, [file, folder, program], scope, arguments, environment)| {
        let runner = vec!["/usr/bin/touch".to_owned(), format!("/tmp/example/{file}{name}.ready")];
        let service = Service {
            id: ServiceId::new(format!("{PREFIX}{name}"), scope),
            program: format!("/tmp/example/{program}{name}.sh"),
            arguments: ["-c", "while :; do /usr/bin/sleep 600; done", "sh"].map(str::to_owned).into_iter().chain(arguments).collect(),
            environment: environment.into_iter().map(|(variable, value)| (variable.to_owned(), value)).collect(),
            working_directory: Some(PathBuf::from(format!("/tmp/example/{folder}{name}"))),
            readiness: Some(Readiness::Check { check: Check::Tcp(const { NonZero::new(22).unwrap() }), within: Duration::from_secs(100), runner }),
            ..
        };
        match scope {
            Scope::User => service,
            Scope::System => Service {
                user: Some("trial".to_owned()),
                limits: Limits { memory: NonZero::new(1 << 30), cpus: NonZero::new(2), files: NonZero::new(4096) },
                restart: Restart::Always,
                attempts: Attempts::Count(const { NonZero::new(5).unwrap() }),
                stop: Stop { signal: Some(Signal::Hup), within: Duration::ZERO },
                background: true,
                ..service
            },
        }
    })
}

fn words(received: &[u8]) -> Vec<String> { received.strip_suffix(b"\0").unwrap_or_default().split(|byte| *byte == 0).map(|word| String::from_utf8_lossy(word).into_owned()).collect() }

fn calendars() -> impl Strategy<Value = (Vec<String>, Option<&'static str>, i64)> {
    const SINCE: i64 = 1_672_531_200;
    let clocks = select(vec![("*", None), ("*", Some("Asia/Kolkata")), ("0", Some("Asia/Kolkata")), ("5,22", Some("Europe/Berlin")), ("9-17/4", Some("America/New_York"))]);
    let days = (select(vec!["*", "1", "15W", "28W", "L", "LW", "*/10", "28-31", "13,L"]), select(vec!["*", "2", "4-6", "1,7", "*/5"]), select(vec!["*", "MON", "6,0", "1-5", "5#2", "5L", "+5"]));
    let pattern = (select(vec!["0", "30", "*/20"]), select(vec!["0", "7", "*/15", "3,41"]), days, select(vec!["*", "*", "2028-2029", "2031,2033"]));
    (clocks, vec(pattern, 1..3), SINCE..SINCE + 1_461 * 86_400).prop_map(|((hour, zone), dates, base)| {
        (dates.into_iter().map(|(second, minute, (day, month, weekday), year)| format!("{second} {minute} {hour} {day} {month} {weekday} {year}")).collect(), zone, base)
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_process_receives_what_its_service_states_to_the_byte() -> Result<(), Box<dyn Error>> {
    const PLACES: &str = r#"while test $# -gt 0; do mkdir "$1" && ln -s /bin/sh "$2" || exit; shift 2; done"#;
    const RECEIVED: &str = r#"test -e "$2" && cat "/proc/$1/cmdline" && printf '\1' && cat "/proc/$1/environ" && printf '\1' && readlink -n "/proc/$1/cwd""#;
    let (_container, client) = Container::start().await?;
    let mut services = manager(Machine::from(client)).await?;
    services.user.state = PathBuf::from(r"/tmp/example/st[a]te* 5%\d");
    let wanted = vec(started(), 36).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let places = wanted.iter().flat_map(|service| service.working_directory.clone().into_iter().chain([PathBuf::from(&service.program)]));
    services.machine.exec(shell(PLACES, places), &[], Privilege::User).await?;
    services.reconcile(PREFIX, &wanted, PARALLEL).await.map_err(first)?;
    for Service { id, program, arguments, environment, working_directory, readiness, .. } in wanted {
        let (manager, settings) = if id.scope == Scope::User { ("--user", USER) } else { ("--system", SYSTEM) };
        let listed = String::from_utf8(services.machine.exec(["systemctl", manager, "show", &format!("{}.service", id.name)], &[], Privilege::User).await?)?;
        let listed = listed.lines().collect::<BTreeSet<_>>();
        assert_eq!(settings.lines().filter(|line| !listed.contains(line)).collect::<Vec<_>>(), [""; 0], "{id} is shown as {listed:#?}");

        let pid = listed.iter().find_map(|line| line.strip_prefix("MainPID=")).ok_or("systemd shows the main process")?;
        let Some(Readiness::Check { runner, .. }) = readiness else { return Err("each drawn service has a runner".into()) };
        let received = services.machine.exec(shell(RECEIVED, [Some(pid), runner.last().map(String::as_str)].into_iter().flatten()), &[], Privilege::Root).await?;
        let [line, variables, folder]: [&[u8]; 3] = received.split(|byte| *byte == 1).collect::<Vec<_>>().try_into().map_err(|parts: Vec<_>| format!("{parts:?}"))?;
        let (held, command) = (words(variables), iter::once(program).chain(arguments).collect::<Vec<_>>());
        let environment = iter::chain([("PATH".to_owned(), Manager::Systemd.default_path().to_owned())], environment).collect::<BTreeMap<_, _>>();
        let missing = environment.iter().map(|(name, value)| format!("{name}={value}")).filter(|variable| !held.contains(variable)).collect::<Vec<_>>();
        assert_eq!((words(line), missing, Some(PathBuf::from(str::from_utf8(folder)?))), (command, Vec::new(), working_directory), "{id} holds {held:?}");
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
            Some(name) => Some(TimeZone::tzif(name, &services.machine.read(&Path::new("/usr/share/zoneinfo").join(name), Privilege::User).await?.ok_or("the container holds the zone")?)?),
            None => None,
        };
        let base = Timestamp::from_second(second)?;
        let crons = patterns.iter().map(|pattern| pattern.parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
        let from = base.to_zoned_datetime(zone.clone().unwrap_or(TimeZone::UTC));
        let stated = crons.iter().flat_map(|cron| cron.iter_after(from.clone()).take(TIMES)).map(|time| time.timestamp()).sorted().dedup().take(TIMES).collect::<Vec<_>>();

        let schedule = Schedule { timing: Timing::Calendar { patterns: NEVec::try_from_vec(crons).ok_or("a calendar has a pattern")?, zone }, ..HOURLY };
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
