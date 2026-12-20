use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use serde_json::{Value, json};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::CommandLine;
use zirbana_supervisor::error::SupervisorError;
use zirbana_supervisor::jobs::{File, JobKey, Kind};
use zirbana_supervisor::schedule::{Schedule, ScheduledJob};

use super::home;

fn command() -> Result<CommandLine, zirbana_document::error::Refusal> { Ok(CommandLine { program: "/opt/bin/export".parse()?, arguments: ["--region", "west %2"].map(str::to_owned).into() }) }

fn linux(job: &ScheduledJob<'_>, folder: &str) -> Result<(String, String), Box<dyn core::error::Error>> {
    let written = job.files(Os::Linux, home(Os::Linux))?;
    let names = written.iter().map(|(path, file)| (path.as_path(), file.kind)).collect::<Vec<_>>();
    let service = Path::new(folder).join("zirbana.tools.local.export.service");
    let timer = Path::new(folder).join("zirbana.tools.local.export.timer");
    assert_eq!(names, [(service.as_path(), Kind::Service), (timer.as_path(), Kind::Timer)]);
    let unit = |path: &Path| -> Result<String, Box<dyn core::error::Error>> { Ok(String::from_utf8(written.get(path).ok_or("missing scheduled unit")?.bytes.clone())?) };
    Ok((unit(&timer)?, unit(&service)?))
}

fn macos(written: BTreeMap<PathBuf, File>, path: &str) -> Result<Value, Box<dyn core::error::Error>> {
    assert_eq!(written.iter().map(|(path, file)| (path.as_path(), file.kind)).collect::<Vec<_>>(), [(Path::new(path), Kind::List)]);
    super::launchd::property_list(written)
}

#[test]
fn a_daily_schedule_runs_the_command_once_at_each_distinct_wall_clock_time() -> Result<(), Box<dyn core::error::Error>> {
    let morning = "07:13:00".parse()?;
    let night = "22:49:00".parse()?;
    let times = NEVec::from((night, vec![morning, night]));
    let job = ScheduledJob { job: JobKey::new("zirbana.tools.local.export".to_owned(), Scope::System), schedule: Schedule::Daily(&times), command: &command()?, cwd: Some(Path::new("/srv/export")) };
    let list = macos(job.files(Os::Macos, home(Os::Macos))?, "/Library/LaunchDaemons/zirbana.tools.local.export.plist")?;
    assert_eq!(
        ["Label", "LimitLoadToSessionType", "RunAtLoad", "KeepAlive", "StartCalendarInterval", "StartInterval", "ProgramArguments", "WorkingDirectory"].map(|key| &list[key]),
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
    assert_eq!(
        timer.lines().filter(|line| !line.is_empty()).collect::<Vec<_>>(),
        ["[Timer]", "OnCalendar=*-*-* 07:13:00", "OnCalendar=*-*-* 22:49:00", "Persistent=true", "[Install]", "WantedBy=timers.target",]
    );
    assert_eq!(service.lines().collect::<Vec<_>>(), ["[Service]", "Type=oneshot", r#"ExecStart=:/opt/bin/export --region "west %%2""#, "WorkingDirectory=/srv/export"]);
    let off_minute = "07:13:02".parse()?;
    let times = NEVec::new(off_minute);
    let job = ScheduledJob { schedule: Schedule::Daily(&times), ..job };
    assert_matches!(job.files(Os::Macos, home(Os::Macos)), Err(SupervisorError::Schedule { platform: Os::Macos, time }) if time == off_minute);
    let (timer, _) = linux(&job, "/etc/systemd/system")?;
    assert_eq!(timer.lines().filter(|line| line.starts_with("OnCalendar=")).collect::<Vec<_>>(), ["OnCalendar=*-*-* 07:13:02"]);
    Ok(())
}

#[test]
fn a_recurring_interval_preserves_native_timer_precision_and_user_scope() -> Result<(), Box<dyn core::error::Error>> {
    let job = ScheduledJob { job: JobKey::new("zirbana.tools.local.export".to_owned(), Scope::User), schedule: Schedule::Interval("23s".parse()?), command: &command()?, cwd: None };
    let list = macos(job.files(Os::Macos, home(Os::Macos))?, "/Users/dev/Library/LaunchAgents/zirbana.tools.local.export.plist")?;
    assert_eq!(
        ["LimitLoadToSessionType", "StartInterval", "StartCalendarInterval", "RunAtLoad", "WorkingDirectory"].map(|key| &list[key]),
        [&json!(["Aqua", "Background"]), &json!(23), &Value::Null, &json!(false), &Value::Null],
    );
    let job = ScheduledJob { schedule: Schedule::Interval("23s 1us".parse()?), ..job };
    assert_matches!(job.files(Os::Macos, home(Os::Macos)), Err(SupervisorError::Interval { platform: Os::Macos, every }) if every == Duration::new(23, 1_000));
    let (timer, service) = linux(&job, "/home/dev/.config/systemd/user")?;
    assert_eq!(timer.lines().filter(|line| line.starts_with("On")).collect::<Vec<_>>(), ["OnActiveSec=23000001us", "OnUnitActiveSec=23000001us"]);
    assert_eq!(service.lines().collect::<Vec<_>>(), ["[Service]", "Type=oneshot", r#"ExecStart=:/opt/bin/export --region "west %%2""#]);
    Ok(())
}
