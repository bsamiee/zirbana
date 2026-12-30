use core::error::Error;
use core::time::Duration;
use std::path::Path;

use jiff::Timestamp;
use nonempty_collections::nev;
use serde_json::Value;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Manager, Schedule, Service, Timing, Trigger};
use zirbana_ssh_tests::Container;

use crate::fixtures::{property_list, service, services};

// --- [FIXTURES] ------------------------------------------------------------------------

const STAND_INS: &str = r#"
    printf '%s\n' 'package Clock; *CORE::GLOBAL::time = sub () { $ENV{NOW} }; $INC{"Time/HiRes.pm"} = 1;' > /tmp/Clock.pm
    printf '%s\n' '#!/bin/sh' 'echo "$BLAME"' > /bin/launchctl
    printf '%s\n' '#!/bin/sh' 'echo "kern.sleeptime: { sec = $SLEPT, usec = 0 } kern.waketime: { sec = $WOKE, usec = 0 }"' > /usr/sbin/sysctl
    chmod +x /bin/launchctl /usr/sbin/sysctl"#;

const CALENDAR: &str = "xpc event";

const REQUEST: &str = "non-ipc demand";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_job_of_a_leap_day_ends_at_a_start_launchd_moved_to_april_and_makes_up_a_missed_one() -> Result<(), Box<dyn Error>> {
    let schedule = Schedule { timing: Timing::Calendar { patterns: nev!["7 5 29 2 *".parse()?], zone: None }, within: Duration::from_mins(5) };
    let export = Service { trigger: Trigger::Schedule { schedule, .. }, ..service("export", Scope::User, &["/usr/bin/echo", "ran"]) };
    let files = services(Manager::Launchd, Path::new("/Users/dev")).files(&export)?;
    let job = property_list(&files, "/Users/dev/Library/LaunchAgents/example.export.plist")?;
    let words = job.get("ProgramArguments").and_then(Value::as_array).ok_or("the job has no command")?.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    let (container, _client) = Container::start().await?;
    container.exec(&["sh", "-ec", STAND_INS])?;

    let starts = [
        ("on its day", CALENDAR, ["2028-02-29T05:07:20Z", "2028-02-28T22:00:00Z", "2028-02-29T05:00:00Z"], "ran"),
        ("on 1 April of a common year", CALENDAR, ["2027-04-01T05:07:20Z", "2027-03-31T22:00:00Z", "2027-04-01T05:00:00Z"], ""),
        ("on 1 April by request", REQUEST, ["2027-04-01T05:07:20Z", "2027-03-31T22:00:00Z", "2027-04-01T05:00:00Z"], "ran"),
        ("after a sleep over its day", CALENDAR, ["2028-04-01T08:00:20Z", "2028-02-28T22:00:00Z", "2028-04-01T08:00:00Z"], "ran"),
        ("after a sleep over 1 April", CALENDAR, ["2027-04-01T08:00:20Z", "2027-03-31T22:00:00Z", "2027-04-01T08:00:00Z"], ""),
    ];
    let started = starts.map(|(start, blame, times, _)| {
        let [now, slept, woke] = times.map(|time| time.parse::<Timestamp>().map(Timestamp::as_second));
        let clock = [format!("NOW={}", now?), format!("SLEPT={}", slept?), format!("WOKE={}", woke?), format!("BLAME={blame}")];
        let command = ["env", "TZ=UTC", "PERL5LIB=/tmp", "PERL5OPT=-MClock"].into_iter().chain(clock.iter().map(String::as_str)).chain(words.iter().copied()).collect::<Vec<_>>();
        Ok::<_, Box<dyn Error>>((start, container.exec(&command)?))
    });
    let started = started.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(started, starts.map(|(start, _, _, output)| (start, output.to_owned())));
    Ok(())
}
