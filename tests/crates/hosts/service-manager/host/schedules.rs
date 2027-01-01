use core::error::Error;
use core::slice;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use croner::Cron;
use itertools::Itertools;
use jiff::{Timestamp, tz::TimeZone};
use nonempty_collections::{NEVec, nev};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use rstest::rstest;
use serde_json::Value;
use tokio::time::timeout;
use zirbana_machine::files::Content;
use zirbana_service_manager::supervision::{Period, Scope, Stop};
use zirbana_service_manager::{Control, Manager, ProcessState, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing, Trigger};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{DEADLINE, Host, NOTHING, exporting, pending, settles};
use crate::fixtures::{HOURLY, property_list, service, services};

// --- [VALUES] --------------------------------------------------------------------------

const BEGIN: &str = "systemctl start --no-block example.export.service; until test -e /tmp/armed; do sleep 0.1; done";

const MISSED: &str = "
    systemctl stop example.export.timer
    touch -d '8 days ago' /var/lib/systemd/timers/stamp-example.export.timer
    systemctl start example.export.timer
    until test -e /tmp/armed; do sleep 0.1; done";

const SLOW: &str = r#"
    mkdir /etc/systemd/system/example.export.service.d
    printf '[Service]\nExecStartPre=/bin/sh -c "sleep 2; echo before >> /tmp/steps"\nExecStop=/bin/sh -c "sleep 2; echo after >> /tmp/steps"\n' \
        > /etc/systemd/system/example.export.service.d/slow.conf
    systemctl daemon-reload
    systemctl start --no-block example.export.service"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn weekly(script: &str) -> Service {
    let schedule = Schedule { timing: Timing::Interval(const { Period::from_mins(7 * 24 * 60).unwrap() }), within: Duration::from_secs(2) };
    Service { trigger: Trigger::Schedule { schedule, .. }, stop: Stop { signal: None, within: Duration::from_secs(1) }, ..exporting(script) }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RUNS]

#[rstest]
#[case::stopped_by_a_signal(exporting("touch /tmp/armed; exec sleep 600"), BEGIN, async |services: &ServiceManager, id: &ServiceId| services.stop(id).await, ExitStatus::Signalled(15), "")]
#[case::over_at_the_signal(
    exporting("trap 'exit 7' TERM; touch /tmp/armed; while :; do sleep 0.1; done"), BEGIN, async |services: &ServiceManager, id: &ServiceId| services.stop(id).await, ExitStatus::Exited(7), ""
)]
#[case::missed_while_the_machine_was_off_and_too_long(
    weekly("trap : TERM; touch /tmp/armed; while :; do sleep 0.1; done"), MISSED, async |services: &ServiceManager, id: &ServiceId| services.wait_until_ended(id).await, ExitStatus::Signalled(9), ""
)]
#[case::with_steps_around_its_program(
    exporting("echo run >> /tmp/steps"), SLOW, async |services: &ServiceManager, id: &ServiceId| services.wait_until_ended(id).await, ExitStatus::Exited(0), "before\nrun\nafter"
)]
#[tokio::test]
async fn a_run_tells_how_it_ended_once_nothing_of_it_is_under_way(
    #[case] export: Service,
    #[case] begin: &str,
    #[case] ending: impl AsyncFn(&ServiceManager, &ServiceId) -> Result<ServiceStatus, ServiceError>,
    #[case] want: ExitStatus,
    #[case] steps: &str,
) -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    host.apply(slice::from_ref(&export)).await?;
    assert_eq!(host.process(&export.id).await?, ProcessState::NotLoaded, "nothing was missed yet");
    host.sh(begin)?;
    let ended = timeout(DEADLINE, ending(&host.services, &export.id)).await??;
    assert_eq!((ended.process, ended.exited_at.is_some(), host.sh("cat /tmp/steps 2>/dev/null || :")?.as_str()), (ProcessState::Ended(want), true, steps), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_service_removes_itself_at_the_first_start_without_the_path_it_depends_on() -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    host.sh("touch /tmp/anchor")?;
    let export = Service { environment: [("REGION".to_owned(), "west".to_owned())].into(), while_exists: Some("/tmp/anchor".into()), ..exporting("touch /tmp/exported") };
    host.apply(slice::from_ref(&export)).await?;
    host.services.control(&export.id, Control::Start).await?;
    host.sh("rm /tmp/exported /tmp/anchor")?;
    assert_eq!(pending(host.group(), slice::from_ref(&export)).await?, NOTHING, "it stays until it starts again");
    drop(host.services.control(&export.id, Control::Start).await);
    settles(&(Vec::new(), Vec::new()), async || Ok(host.left().await?)).await?;
    host.sh("test ! -e /tmp/exported")?;
    Ok(())
}

// --- [CALENDARS]

#[tokio::test]
async fn a_timer_elapses_at_the_times_its_patterns_state() -> Result<(), Box<dyn Error>> {
    const PATTERN: &str = r"(0|30|\*/20) (0|7|\*/15|3,41) HOUR (\*|1|15W|28W|L|LW|\*/10|28-31|13,L) (\*|2|4-6|1,7|\*/5) (\*|MON|6,0|1-5|5#2|5L|\+5) (\*|2028-2029|2031,2033)";
    const TIMES: usize = 10;
    const SINCE: i64 = 1_672_531_200;
    let soonest = |times: BTreeSet<Timestamp>| times.into_iter().take(TIMES).collect::<Vec<_>>();
    let Host { services, container: _container } = Host::start().await?;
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
        let export = Service { trigger: Trigger::Schedule { schedule, .. }, ..exporting(":") };
        let units = String::from_utf8(services.files(&export)?.values().filter_map(Content::bytes).collect::<Vec<_>>().concat())?;
        let command = ["systemd-analyze", "calendar", &format!("--iterations={TIMES}"), &format!("--base-time=@{second}")].map(str::to_owned);
        let events = units.lines().filter_map(|line| line.strip_prefix("OnCalendar=")).map(str::to_owned);
        let listed = services.machine.text(command.into_iter().chain(events)).await?;
        let times = listed.lines().filter_map(|line| line.strip_suffix(" UTC")?.rsplitn(3, ' ').collect_tuple());
        let elapsed = times.filter_map(|(time, date, _)| format!("{date}T{time}Z").parse().ok()).collect();
        assert_eq!(soonest(elapsed), soonest(expected), "{patterns:?} at {hour} in {place} after {base}:\n{listed}");
    }
    Ok(())
}

#[tokio::test]
async fn a_job_of_a_leap_day_ends_at_a_start_launchd_moved_to_april_and_makes_up_a_missed_one() -> Result<(), Box<dyn Error>> {
    const STAND_INS: &str = r#"
        printf '%s\n' 'package Clock; *CORE::GLOBAL::time = sub () { $ENV{NOW} }; $INC{"Time/HiRes.pm"} = 1;' > /tmp/Clock.pm
        printf '%s\n' '#!/bin/sh' 'echo "$BLAME"' > /bin/launchctl
        printf '%s\n' '#!/bin/sh' 'echo "kern.sleeptime: { sec = $SLEPT, usec = 0 } kern.waketime: { sec = $WOKE, usec = 0 }"' > /usr/sbin/sysctl
        chmod +x /bin/launchctl /usr/sbin/sysctl"#;
    let schedule = Schedule { timing: Timing::Calendar { patterns: nev!["7 5 29 2 *".parse()?], zone: None }, within: Duration::from_mins(5) };
    let export = Service { trigger: Trigger::Schedule { schedule, .. }, ..service("export", Scope::User, &["/usr/bin/echo", "ran"]) };
    let job = property_list(&services(Manager::Launchd, Path::new("/Users/dev")).files(&export)?, "/Users/dev/Library/LaunchAgents/example.export.plist")?;
    let words = job.get("ProgramArguments").and_then(Value::as_array).ok_or("the job has no command")?.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    let host = Host::start().await?;
    host.sh(STAND_INS)?;

    let starts = [
        ("on its day", "xpc event", ["2028-02-29T05:07:20Z", "2028-02-28T22:00:00Z", "2028-02-29T05:00:00Z"], "ran"),
        ("on 1 April of a common year", "xpc event", ["2027-04-01T05:07:20Z", "2027-03-31T22:00:00Z", "2027-04-01T05:00:00Z"], ""),
        ("on 1 April by request", "non-ipc demand", ["2027-04-01T05:07:20Z", "2027-03-31T22:00:00Z", "2027-04-01T05:00:00Z"], "ran"),
        ("after a sleep over its day", "xpc event", ["2028-04-01T08:00:20Z", "2028-02-28T22:00:00Z", "2028-04-01T08:00:00Z"], "ran"),
        ("after a sleep over 1 April", "xpc event", ["2027-04-01T08:00:20Z", "2027-03-31T22:00:00Z", "2027-04-01T08:00:00Z"], ""),
    ];
    for (start, blame, times, output) in starts {
        let [now, slept, woke] = times.map(|time| time.parse::<Timestamp>().map(Timestamp::as_second));
        let clock = [format!("NOW={}", now?), format!("SLEPT={}", slept?), format!("WOKE={}", woke?), format!("BLAME={blame}")];
        let command = ["env", "TZ=UTC", "PERL5LIB=/tmp", "PERL5OPT=-MClock"].into_iter().chain(clock.iter().map(String::as_str)).chain(words.iter().copied()).collect::<Vec<_>>();
        assert_eq!(host.container.exec(&command)?, output, "{start}");
    }
    Ok(())
}
