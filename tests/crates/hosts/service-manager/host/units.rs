use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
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
use zirbana_service_manager::{Readiness, Schedule, Service, ServiceId, Timing};
use zirbana_ssh_tests::Container;

use super::fixtures::{HOURLY, PARALLEL, PREFIX, first, manager, sleeper};

// --- [FIXTURES] ------------------------------------------------------------------------

fn started() -> impl Strategy<Value = Service> {
    const TEXT: &str = r#"[ahx4é🦀 \t\n\r\x1b\\'"$%;#}{-]{0,8}"#;
    let variables = btree_map(select(vec!["PATH", "lower", "_Under9"]), TEXT, 0..3);
    let drawn = ("[a-z]{12}", [r#"[ahé🦀 \\'"$%;#}{-]{0,8}"#, "[ahé🦀 $%;#}{-]{0,8}"], select(Scope::ALL.to_vec()), vec(TEXT, 0..5), variables);
    drawn.prop_map(|(name, [folder, program], scope, arguments, environment)| {
        let folder = format!("/tmp/example/{folder}{name}");
        let runner = vec!["/usr/bin/touch".to_owned(), format!("{folder}/ready")];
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
            restart: Restart::Always,
            attempts,
            readiness: Some(Readiness::Check { check: Check::Tcp(NonZero::<u16>::MIN), within: Duration::from_secs(100), runner }),
            stop: Stop { signal: Some(Signal::Hup), within: Duration::ZERO },
            ..
        }
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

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
    services.machine.exec(shell(PLACES, places), &[], Privilege::User).await?;
    services.reconcile(PREFIX, &wanted, PARALLEL).await.map_err(first)?;
    for Service { id, program, arguments, environment, working_directory, .. } in wanted {
        let (manager, own) = match id.scope {
            Scope::User => ("--user", "StartLimitIntervalUSec=0"),
            Scope::System => ("--system", "User=trial\nWants=network-online.target\nStartLimitBurst=5\nStartLimitIntervalUSec=infinity"),
        };
        let unit = format!("{}.service", id.name);
        let shown = String::from_utf8(services.machine.exec(["systemctl", manager, "show", &unit], &[], Privilege::User).await?)?;
        let shown = shown.lines().collect::<BTreeSet<_>>();
        let absent = iter::chain(SETTINGS.lines(), own.lines()).filter(|line| !shown.contains(line)).collect::<Vec<_>>();
        assert_eq!(absent, [""; 0], "{id} is shown as {shown:#?}");
        let pid = shown.iter().find_map(|line| line.strip_prefix("MainPID=")).ok_or("systemd shows the main process")?;
        let received = String::from_utf8(services.machine.exec(shell(RECEIVED, [pid]), &[], Privilege::Root).await?)?;
        let [line, variables, folder] = received.split('\x01').collect_array().ok_or("a command, its variables and its folder")?;
        let held = variables.split_terminator('\0').collect::<BTreeSet<_>>();
        let missing = environment.iter().map(|(name, value)| format!("{name}={value}")).filter(|stated| !held.contains(stated.as_str())).collect::<Vec<_>>();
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
        let rules = services.machine.read(&Path::new("/usr/share/zoneinfo").join(place), Privilege::User).await?.ok_or("the container holds the zone")?;
        let (zone, base) = (TimeZone::tzif(place, &rules)?, Timestamp::from_second(second)?);
        let crons = patterns.iter().map(|pattern| pattern.replace("HOUR", hour).parse::<Cron>()).collect::<Result<Vec<_>, _>>()?;
        let from = base.to_zoned_datetime(zone.clone());
        let stated = crons.iter().flat_map(|cron| cron.iter_after(from.clone()).take(TIMES)).map(|time| time.timestamp()).collect();
        let schedule = Schedule { timing: Timing::Calendar { patterns: NEVec::try_from_vec(crons).ok_or("a calendar has a pattern")?, zone: Some(zone) }, ..HOURLY };
        let export = Service { schedule: Some(schedule), restart: Restart::Never, ..sleeper("export", Scope::System, "0") };
        let written = services.files(&export)?.into_values().filter_map(|entry| if let Entry::File(bytes) = entry { Some(bytes) } else { None });
        let units = String::from_utf8(written.collect::<Vec<_>>().concat())?;
        let command = ["systemd-analyze", "calendar", &format!("--iterations={TIMES}"), &format!("--base-time=@{second}")].map(str::to_owned);
        let events = units.lines().filter_map(|line| line.strip_prefix("OnCalendar=")).map(str::to_owned);
        let listed = String::from_utf8(services.machine.exec(command.into_iter().chain(events), &[], Privilege::User).await?)?;
        let times = listed.lines().filter_map(|line| line.strip_suffix(" UTC")?.rsplitn(3, ' ').collect_tuple());
        let elapsed = times.filter_map(|(time, date, _)| format!("{date}T{time}Z").parse().ok()).collect();
        assert_eq!(soonest(elapsed), soonest(stated), "{patterns:?} at {hour} in {place} after {base}:\n{listed}");
    }
    Ok(())
}
