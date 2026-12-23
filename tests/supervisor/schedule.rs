use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::daemon::{CommandLine, Scope};
use zirbana::host::Os;
use zirbana_service_manager::SupervisorError;
use zirbana_service_manager::endpoint::Endpoint;
use zirbana_service_manager::jobs::{File, JobKey, Kind, Status};
use zirbana_service_manager::schedule::{Schedule, ScheduledJob, TimerStatus, status};

use super::home;
use super::ssh::with_host;
use super::systemd::sections;

fn command() -> Result<CommandLine, zirbana::errors::Refusal> { Ok(CommandLine { program: "/opt/bin/export".parse()?, arguments: ["--region", "west %2"].map(str::to_owned).into() }) }

fn linux(job: &ScheduledJob<'_>, folder: &str) -> Result<(String, String), Box<dyn core::error::Error>> {
    let written = job.files(Os::Linux, home(Os::Linux))?;
    let names = written.iter().map(|(path, file)| (path.as_path(), file.kind)).collect::<Vec<_>>();
    let service = Path::new(folder).join("zirbana.tools.local.export.service");
    let timer = Path::new(folder).join("zirbana.tools.local.export.timer");
    assert_eq!(names, [(service.as_path(), Kind::Service), (timer.as_path(), Kind::Timer)]);
    let unit = |path: &Path| -> Result<String, Box<dyn core::error::Error>> { Ok(String::from_utf8(written.get(path).ok_or("missing scheduled unit")?.bytes.clone())?) };
    Ok((unit(&timer)?, unit(&service)?))
}

fn macos(written: &BTreeMap<PathBuf, File>, path: &str) -> Result<Value, Box<dyn core::error::Error>> {
    assert_eq!(written.iter().map(|(target, file)| (target.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), Kind::List)]);
    super::launchd::property_list(written)
}

#[test]
fn daily_schedules_enroll_each_distinct_wall_clock_time_and_keep_supported_precision() -> Result<(), Box<dyn core::error::Error>> {
    let patterns = nev!["49 22 * * *".parse()?, "13 7 * * *".parse()?, "49 22 * * *".parse()?];
    let job = ScheduledJob {
        job: JobKey::new("zirbana.tools.local.export".to_owned(), Scope::System),
        schedule: Schedule::Calendar { patterns: &patterns, zone: None },
        command: &command()?,
        env: &BTreeMap::new(),
        cwd: Some(Path::new("/srv/export")),
    };
    let list = macos(&job.files(Os::Macos, home(Os::Macos))?, "/Library/LaunchDaemons/zirbana.tools.local.export.plist")?;
    assert_eq!(
        ["Label", "LimitLoadToSessionType", "RunAtLoad", "KeepAlive", "StartCalendarInterval", "StartInterval", "ProgramArguments", "WorkingDirectory"]
            .map(|key| list.get(key).unwrap_or(&Value::Null)),
        [
            &json!("zirbana.tools.local.export"),
            &json!(["System"]),
            &json!(false),
            &Value::Null,
            &json!([{"Hour": 7, "Minute": 13}, {"Hour": 22, "Minute": 49}]),
            &Value::Null,
            &json!(["/opt/bin/export", "--region", "west %2"]),
            &json!("/srv/export"),
        ],
    );
    let (timer, service) = linux(&job, "/etc/systemd/system")?;
    assert_eq!(sections(&timer)?, BTreeMap::from([("Timer", vec!["OnCalendar=*-*-* 07:13:00", "OnCalendar=*-*-* 22:49:00", "Persistent=true"]), ("Install", vec!["WantedBy=timers.target"]),]));
    assert_eq!(sections(&service)?, BTreeMap::from([("Service", vec![r#"ExecStart=:/opt/bin/export --region "west %%2""#, "Type=oneshot", "WorkingDirectory=/srv/export"])]));
    let precise = nev!["13 7 * * *".parse()?, "2 13 7 * * *".parse()?];
    let job = ScheduledJob { schedule: Schedule::Calendar { patterns: &precise, zone: None }, ..job };
    assert_matches!(job.files(Os::Macos, home(Os::Macos)), Err(SupervisorError::Schedule { platform: Os::Macos, patterns: refused }) if refused.as_ref() == &[precise.last().to_string()]);
    let (seconds, _) = linux(&job, "/etc/systemd/system")?;
    assert_eq!(sections(&seconds)?.get("Timer").map(Vec::as_slice), Some(["AccuracySec=1us", "OnCalendar=*-*-* 07:13:00", "OnCalendar=*-*-* 07:13:02", "Persistent=true"].as_slice()),);
    Ok(())
}

#[test]
fn a_recurring_interval_preserves_native_timer_precision_and_user_scope() -> Result<(), Box<dyn core::error::Error>> {
    let job =
        ScheduledJob { job: JobKey::new("zirbana.tools.local.export".to_owned(), Scope::User), schedule: Schedule::Interval("23s".parse()?), command: &command()?, env: &BTreeMap::new(), cwd: None };
    let list = macos(&job.files(Os::Macos, home(Os::Macos))?, "/Users/dev/Library/LaunchAgents/zirbana.tools.local.export.plist")?;
    assert_eq!(
        ["LimitLoadToSessionType", "StartInterval", "StartCalendarInterval", "RunAtLoad", "WorkingDirectory"].map(|key| list.get(key).unwrap_or(&Value::Null)),
        [&json!(["Aqua", "Background"]), &json!(23), &Value::Null, &json!(false), &Value::Null],
    );
    let job = ScheduledJob { schedule: Schedule::Interval("23s 1us".parse()?), ..job };
    assert_matches!(job.files(Os::Macos, home(Os::Macos)), Err(SupervisorError::Interval { platform: Os::Macos, every }) if every == Duration::new(23, 1_000));
    let (timer, service) = linux(&job, "/home/dev/.config/systemd/user")?;
    assert_eq!(sections(&timer)?, BTreeMap::from([("Timer", vec!["AccuracySec=1us", "OnActiveSec=23000001us", "OnUnitActiveSec=23000001us"]), ("Install", vec!["WantedBy=timers.target"]),]));
    assert_eq!(sections(&service)?, BTreeMap::from([("Service", vec![r#"ExecStart=:/opt/bin/export --region "west %%2""#, "Type=oneshot"])]));
    Ok(())
}

#[test]
fn weekday_calendar_preserves_distinct_days_and_applies_an_explicit_zone_only_where_supported() -> Result<(), Box<dyn core::error::Error>> {
    let patterns = nev!["35 9 * * WED".parse()?, "35 9 * * SUN".parse()?, "35 9 * * WED".parse()?, "24 18 * * *".parse()?];
    let job = ScheduledJob {
        job: JobKey::new("zirbana.tools.local.export".to_owned(), Scope::System),
        schedule: Schedule::Calendar { patterns: &patterns, zone: None },
        command: &command()?,
        env: &BTreeMap::new(),
        cwd: None,
    };
    let list = macos(&job.files(Os::Macos, home(Os::Macos))?, "/Library/LaunchDaemons/zirbana.tools.local.export.plist")?;
    let mut calendar = list.get("StartCalendarInterval").and_then(Value::as_array).ok_or("weekday calendar is missing")?.clone();
    calendar.sort_by_key(|entry| entry.get("Weekday").and_then(Value::as_i64));
    assert_eq!(calendar, [json!({"Hour":18,"Minute":24}), json!({"Weekday":0,"Hour":9,"Minute":35}), json!({"Weekday":3,"Hour":9,"Minute":35}),], "{list}");
    let utc = TimeZone::UTC;
    let job = ScheduledJob { schedule: Schedule::Calendar { patterns: &patterns, zone: Some(&utc) }, ..job };
    let (timer, _) = linux(&job, "/etc/systemd/system")?;
    assert_eq!(
        sections(&timer)?.get("Timer").map(Vec::as_slice),
        Some(["OnCalendar=*-*-* 18:24:00 UTC", "OnCalendar=Sun *-*-* 09:35:00 UTC", "OnCalendar=Wed *-*-* 09:35:00 UTC", "Persistent=true"].as_slice()),
        "{timer}",
    );
    assert_matches!(job.files(Os::Macos, home(Os::Macos)), Err(SupervisorError::ScheduleTimeZone { platform: Os::Macos, zone }) if zone.contains("UTC"), "the native calendar can use its host's zone");
    Ok(())
}

#[rstest]
#[case::armed("active", "enabled", Some(1_797_742_222_654_321_u64), true, true, true)]
#[case::active_but_not_enabled("active", "disabled", Some(1_797_742_222_654_321_u64), true, false, false)]
#[case::enabled_but_inactive("inactive", "enabled", None, false, true, false)]
#[tokio::test]
async fn timer_status_keeps_activity_and_enablement_separate_from_the_failed_run(
    #[case] activity: &'static str,
    #[case] enrollment: &'static str,
    #[case] next: Option<u64>,
    #[case] active: bool,
    #[case] enabled: bool,
    #[case] armed: bool,
) -> Result<(), Box<dyn core::error::Error>> {
    const NAME: &str = "zirbana.tools.local.export";
    let reply = move |command: &str| {
        let words = shlex::split(command).unwrap_or_default();
        let arguments = words.iter().map(String::as_str).collect::<Vec<_>>();
        match arguments.as_slice() {
            ["sh", "-c", script] if script.contains("/run/user/$(id -u)/systemd/private") => (0, Vec::new()),
            ["sh", "-c", systemctl, "sh", "show", "--property=ActiveState,UnitFileState", "--", "zirbana.tools.local.export.timer"] if systemctl.contains("systemctl --user") =>
                (0, format!("ActiveState={activity}\nUnitFileState={enrollment}\n").into_bytes()),
            ["sh", "-c", systemctl, "sh", "list-timers", "--all", "--output=json", "zirbana.tools.local.export.timer"] if systemctl.contains("systemctl --user") =>
                (0, json!([{"unit":format!("{NAME}.timer"), "activates":format!("{NAME}.service"), "next":next, "last":1_797_742_108_123_456_u64}]).to_string().into_bytes()),
            ["sh", "-c", systemctl, "sh", "show", properties, "--", "zirbana.tools.local.export.service"]
                if systemctl.contains("systemctl --user") && properties.contains("ExecMainCode,ExecMainStatus") =>
                (0, b"LoadState=loaded\nActiveState=failed\nMainPID=0\nExecMainCode=1\nExecMainStatus=23\n".to_vec()),
            _ => (127, command.as_bytes().to_vec()),
        }
    };
    with_host(reply, async |host| {
        let timer = status(Endpoint::Machine(&host), Scope::User, NAME).await?.ok_or("fixture advertised a reachable user manager")?;
        assert_eq!(
            timer,
            TimerStatus {
                active,
                enabled: Some(enabled),
                next: active.then(|| "2026-12-20T04:50:22.654321Z".parse()).transpose()?,
                last: Some("2026-12-20T04:48:28.123456Z".parse()?),
                last_run: Status::Exited { code: 23 },
            }
        );
        assert_eq!(timer.armed(), armed, "{activity}, {enrollment} - {timer:?}");
        Ok(())
    })
    .await
}
