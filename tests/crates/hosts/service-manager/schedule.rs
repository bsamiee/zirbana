use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use nonempty_collections::nev;
use serde_json::{Value, json};
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Field, Manager, Schedule, Service, ServiceError, ServiceId};

use super::fixtures::{home, property_list, sections, services, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const EXPORT: &str = "example.export";

fn export(scope: Scope, schedule: Schedule) -> Service {
    Service { id: ServiceId::new(EXPORT.to_owned(), scope), program: "/opt/bin/export".to_owned(), arguments: ["--region", "west %2"].map(str::to_owned).into(), schedule: Some(schedule), .. }
}

fn files(manager: Manager, scheduled: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { services(manager, Path::new(home(manager))).files(scheduled) }

fn units(scheduled: &Service, folder: &str) -> Result<[String; 2], Box<dyn Error>> {
    let files = files(Manager::Systemd, scheduled)?;
    let timer = Path::new(folder).join("example.export.timer");
    let link = Path::new(folder).join("timers.target.wants/example.export.timer");
    assert_eq!((files.len(), files.get(&link)), (3, Some(&Entry::Link(timer.clone()))), "a timer, its service and its link, and no variables");
    Ok([unit(&files, &timer)?, unit(&files, &Path::new(folder).join("example.export.service"))?])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn daily_schedules_take_each_distinct_time_and_the_precision_their_manager_has() -> Result<(), Box<dyn Error>> {
    let patterns = nev!["49 22 * * *".parse()?, "13 7 * * *".parse()?, "49 22 * * *".parse()?];
    let job = Service { working_directory: Some(PathBuf::from("/srv/export")), ..export(Scope::System, Schedule::Calendar { patterns, zone: None }) };
    let list = property_list(&files(Manager::Launchd, &job)?, "/Library/LaunchDaemons/example.export.plist")?;
    assert_eq!(
        ["Label", "LimitLoadToSessionType", "RunAtLoad", "KeepAlive", "StartCalendarInterval", "StartInterval", "ProgramArguments", "WorkingDirectory"]
            .map(|key| list.get(key).unwrap_or(&Value::Null)),
        [
            &json!(EXPORT),
            &json!(["System"]),
            &json!(false),
            &Value::Null,
            &json!([{"Hour": 7, "Minute": 13}, {"Hour": 22, "Minute": 49}]),
            &Value::Null,
            &json!(["/opt/bin/export", "--region", "west %2"]),
            &json!("/srv/export"),
        ],
    );
    let [timer, service] = units(&job, "/etc/systemd/system")?;
    assert_eq!(sections(&timer)?, BTreeMap::from([("Timer", vec!["OnCalendar=*-*-* 07:13:00", "OnCalendar=*-*-* 22:49:00", "Persistent=true"]), ("Install", vec!["WantedBy=timers.target"])]));
    let run = vec![
        r#"ExecStart=:"/opt/bin/export" "--region" "west %%2""#,
        "Restart=no",
        "StandardError=journal",
        "StandardOutput=journal",
        "TimeoutStopSec=10s",
        "Type=oneshot",
        "WorkingDirectory=/srv/export",
    ];
    assert_eq!(sections(&service)?, BTreeMap::from([("Unit", vec!["After=network-online.target", "StartLimitIntervalSec=0", "Wants=network-online.target"]), ("Service", run)]));
    let precise = nev!["13 7 * * *".parse()?, "2 13 7 * * *".parse()?];
    let job = Service { schedule: Some(Schedule::Calendar { patterns: precise.clone(), zone: None }), ..job };
    assert_matches!(files(Manager::Launchd, &job), Err(ServiceError::Unsupported { field: Field::Schedule, found, .. }) if found == precise.last().to_string());
    let [seconds, _] = units(&job, "/etc/systemd/system")?;
    assert_eq!(sections(&seconds)?.get("Timer").map(Vec::as_slice), Some(["AccuracySec=1us", "OnCalendar=*-*-* 07:13:00", "OnCalendar=*-*-* 07:13:02", "Persistent=true"].as_slice()));
    Ok(())
}

#[test]
fn an_interval_keeps_the_precision_of_its_manager() -> Result<(), Box<dyn Error>> {
    let job = export(Scope::User, Schedule::Interval(Duration::from_secs(23)));
    let list = property_list(&files(Manager::Launchd, &job)?, "/Users/dev/Library/LaunchAgents/example.export.plist")?;
    assert_eq!(
        ["LimitLoadToSessionType", "StartInterval", "StartCalendarInterval", "RunAtLoad", "WorkingDirectory"].map(|key| list.get(key).unwrap_or(&Value::Null)),
        [&json!(["Aqua", "Background"]), &json!(23), &Value::Null, &json!(false), &Value::Null],
    );
    let job = Service { schedule: Some(Schedule::Interval(Duration::new(23, 1_000))), ..job };
    assert_matches!(files(Manager::Launchd, &job), Err(ServiceError::Unsupported { field: Field::Schedule, found, .. }) if found == "23s 1µs");
    let [timer, _] = units(&job, "/home/dev/.config/systemd/user")?;
    assert_eq!(sections(&timer)?, BTreeMap::from([("Timer", vec!["AccuracySec=1us", "OnActiveSec=23s 1µs", "OnUnitActiveSec=23s 1µs"]), ("Install", vec!["WantedBy=timers.target"])]));
    Ok(())
}

#[test]
fn weekdays_stay_distinct_and_a_zone_applies_where_the_manager_has_one() -> Result<(), Box<dyn Error>> {
    let patterns = nev!["35 9 * * WED".parse()?, "35 9 * * SUN".parse()?, "35 9 * * WED".parse()?, "24 18 * * *".parse()?];
    let job = export(Scope::System, Schedule::Calendar { patterns: patterns.clone(), zone: None });
    let list = property_list(&files(Manager::Launchd, &job)?, "/Library/LaunchDaemons/example.export.plist")?;
    let mut calendar = list.get("StartCalendarInterval").and_then(Value::as_array).ok_or("weekday calendar is missing")?.clone();
    calendar.sort_by_key(|entry| entry.get("Weekday").and_then(Value::as_i64));
    assert_eq!(calendar, [json!({"Hour":18,"Minute":24}), json!({"Weekday":0,"Hour":9,"Minute":35}), json!({"Weekday":3,"Hour":9,"Minute":35})], "{list}");
    let job = Service { schedule: Some(Schedule::Calendar { patterns, zone: Some(TimeZone::UTC) }), ..job };
    let [timer, _] = units(&job, "/etc/systemd/system")?;
    assert_eq!(
        sections(&timer)?.get("Timer").map(Vec::as_slice),
        Some(["OnCalendar=*-*-* 18:24:00 UTC", "OnCalendar=Sun *-*-* 09:35:00 UTC", "OnCalendar=Wed *-*-* 09:35:00 UTC", "Persistent=true"].as_slice())
    );
    assert_matches!(files(Manager::Launchd, &job), Err(ServiceError::Unsupported { field: Field::TimeZone, .. }), "launchd follows its host's clock");
    Ok(())
}
