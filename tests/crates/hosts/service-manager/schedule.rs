use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_machine::Machine;
use zirbana_service_manager::{Field, File, Manager, ProcessState, Schedule, ScheduleStatus, ScheduledService, Scope, ServiceError, ServiceId, ServiceManager};
use zirbana_ssh_tests::with_host;

use super::fixtures::{home, property_list, sections, services, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const EXPORT: &str = "example.export";

fn export(scope: Scope, schedule: Schedule) -> ScheduledService {
    ScheduledService {
        id: ServiceId::new(EXPORT.to_owned(), scope),
        schedule,
        program: "/opt/bin/export".to_owned(),
        arguments: ["--region", "west %2"].map(str::to_owned).into(),
        environment: BTreeMap::new(),
        working_directory: None,
        background: false,
    }
}

fn files(manager: Manager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> { services(manager, Path::new(home(manager))).schedule_files(scheduled) }

fn units(scheduled: &ScheduledService, folder: &str) -> Result<[String; 2], Box<dyn Error>> {
    let files = files(Manager::Systemd, scheduled)?;
    assert_eq!(files.len(), 2, "a timer and its service, and no variables");
    Ok([unit(&files, &Path::new(folder).join("example.export.timer"))?, unit(&files, &Path::new(folder).join("example.export.service"))?])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn daily_schedules_take_each_distinct_time_and_the_precision_their_manager_has() -> Result<(), Box<dyn Error>> {
    let patterns = nev!["49 22 * * *".parse()?, "13 7 * * *".parse()?, "49 22 * * *".parse()?];
    let job = ScheduledService { working_directory: Some(PathBuf::from("/srv/export")), ..export(Scope::System, Schedule::Calendar { patterns, zone: None }) };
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
    assert_eq!(sections(&service)?, BTreeMap::from([("Service", vec![r#"ExecStart=:/opt/bin/export --region "west %%2""#, "Type=oneshot", "WorkingDirectory=/srv/export"])]));
    let precise = nev!["13 7 * * *".parse()?, "2 13 7 * * *".parse()?];
    let job = ScheduledService { schedule: Schedule::Calendar { patterns: precise.clone(), zone: None }, ..job };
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
    let job = ScheduledService { schedule: Schedule::Interval(Duration::new(23, 1_000)), ..job };
    assert_matches!(files(Manager::Launchd, &job), Err(ServiceError::Unsupported { field: Field::Schedule, found, .. }) if found == "23s 1µs");
    let [timer, _] = units(&job, "/home/dev/.config/systemd/user")?;
    assert_eq!(sections(&timer)?, BTreeMap::from([("Timer", vec!["AccuracySec=1us", "OnActiveSec=23000001us", "OnUnitActiveSec=23000001us"]), ("Install", vec!["WantedBy=timers.target"])]));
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
    let job = ScheduledService { schedule: Schedule::Calendar { patterns, zone: Some(TimeZone::UTC) }, ..job };
    let [timer, _] = units(&job, "/etc/systemd/system")?;
    assert_eq!(
        sections(&timer)?.get("Timer").map(Vec::as_slice),
        Some(["OnCalendar=*-*-* 18:24:00 UTC", "OnCalendar=Sun *-*-* 09:35:00 UTC", "OnCalendar=Wed *-*-* 09:35:00 UTC", "Persistent=true"].as_slice())
    );
    assert_matches!(files(Manager::Launchd, &job), Err(ServiceError::Unsupported { field: Field::TimeZone, .. }), "launchd follows its host's clock");
    Ok(())
}

#[rstest]
#[case::armed("enabled", true)]
#[case::active_but_not_enabled("disabled", false)]
#[tokio::test]
async fn a_timer_is_armed_once_active_and_enabled_whatever_its_last_run_did(#[case] enrollment: &'static str, #[case] enabled: bool) -> Result<(), Box<dyn Error>> {
    let reply = move |command: &str| {
        let words = shlex::split(command).unwrap_or_default();
        match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["sh", "-c", script] if script.contains("/systemd/private") => (0, Vec::new()),
            [.., "show", "--property=ActiveState,UnitFileState", "--", "example.export.timer"] => (0, format!("ActiveState=active\nUnitFileState={enrollment}\n").into_bytes()),
            [.., "list-timers", "--all", "--output=json", "example.export.timer"] =>
                (0, json!([{"unit":"example.export.timer", "activates":"example.export.service", "next":1_797_742_222_654_321_u64, "last":1_797_742_108_123_456_u64}]).to_string().into_bytes()),
            [.., "show", _, "--", "example.export.service"] => (0, b"LoadState=loaded\nActiveState=failed\nMainPID=0\nExecMainCode=1\nExecMainStatus=23\n".to_vec()),
            _ => (127, command.as_bytes().to_vec()),
        }
    };
    with_host(reply, async |host| {
        let services = ServiceManager { machine: Machine::from(host), ..services(Manager::Systemd, Path::new("/home/dev")) };
        let timer = services.schedule_status(Scope::User, EXPORT).await?.ok_or("the fixture answers as a running user manager")?;
        let (next, last) = ("2026-12-20T04:50:22.654321Z".parse()?, "2026-12-20T04:48:28.123456Z".parse()?);
        assert_eq!(timer, ScheduleStatus { active: true, enabled: Some(enabled), next: Some(next), last: Some(last), last_run: ProcessState::Exited { code: 23 } });
        assert_eq!(timer.is_armed(), enabled);
        Ok(())
    })
    .await
}
