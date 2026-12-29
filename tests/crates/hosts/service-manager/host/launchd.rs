use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::slice::from_ref;
use core::time::Duration;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, id};

use croner::Cron;
use jiff::{ToSpan, ZonedDateTime};
use nonempty_collections::nev;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_filesystem::existing;
use zirbana_machine::commands::Privilege;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Check, Logs, OnChange, Reload, Restart, Scope, ServiceReload, Stop};
use zirbana_service_manager::{Activation, Control, File, Folders, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{PARALLEL, actions, first};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

struct Session {
    home: TempDir,
    prefix: String,
    services: ServiceManager,
}

impl Session {
    fn new() -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new()?;
        let root = home.path().to_owned();
        let folders = Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root.clone() };
        Ok(Self { home, prefix: format!("probe.{}.", id()), services: ServiceManager::new(Machine::Local, root, folders.clone(), folders) })
    }

    fn script(&self, script: &str) -> Service {
        Service {
            id: ServiceId::new(format!("{}job", self.prefix), Scope::User),
            program: "/bin/sh".to_owned(),
            arguments: ["-c", script].map(str::to_owned).into(),
            stop: Stop { signal: None, within: Duration::from_secs(1) },
            ..
        }
    }

    async fn reconcile(&self, services: &[Service]) -> Result<(), ServiceError> { self.services.reconcile(&self.prefix, services, PARALLEL).await.map_err(first) }

    async fn planned(&self, services: &[Service]) -> Result<Vec<Action>, ServiceError> {
        let observation = self.services.observe(&self.prefix, services).await.map_err(first)?;
        self.services.plan(&self.prefix, services, &observation).map(|plan| actions(&plan)).map_err(first)
    }

    async fn status(&self, service: &Service) -> Result<ServiceStatus, ServiceError> { self.services.status(service.id.scope, &service.id.name).await.map(Option::unwrap_or_default) }

    async fn ended(&self, service: &Service) -> Result<ServiceStatus, Box<dyn Error>> {
        let ending = async {
            loop {
                match self.status(service).await? {
                    ServiceStatus { process: ProcessState::Running { .. }, .. } => sleep(Duration::from_millis(50)).await,
                    ended => break Ok::<_, Box<dyn Error>>(ended),
                }
            }
        };
        timeout(DEADLINE, ending).await?
    }

    async fn logged(&self, service: &Service, lines: usize) -> Result<Vec<String>, Box<dyn Error>> {
        let log = self.services.log_path(&service.id);
        let reading = async {
            loop {
                match fs_err::read_to_string(&log) {
                    Ok(held) if held.lines().count() >= lines => break held.lines().map(str::to_owned).collect(),
                    _ => sleep(Duration::from_millis(50)).await,
                }
            }
        };
        Ok(timeout(DEADLINE, reading).await?)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        const LEAVE: &str = r#"
            uid=$(id -u)
            launchctl list | cut -f3 | grep "^$1" | while read -r job; do launchctl bootout --wait "gui/$uid/$job" || launchctl bootout --wait "user/$uid/$job"; done
            launchctl print-disabled "user/$uid" | grep "\"$1.*=> disabled" | cut -d'"' -f2 | while read -r job; do launchctl enable "user/$uid/$job"; done"#;
        drop(Command::new("/bin/sh").args(["-c", LEAVE, "sh", &self.prefix]).output());
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_job_is_left_alone_returns_after_a_failed_change_and_leaves_nothing() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let job = session.script("exec sleep 600");
    session.reconcile(from_ref(&job)).await?;
    let running = session.status(&job).await?;
    assert_matches!(running.process, ProcessState::Running { .. });
    assert_eq!(session.planned(from_ref(&job)).await?, [Action::Unchanged]);
    session.reconcile(from_ref(&job)).await?;
    assert_eq!(session.status(&job).await?, running, "a second apply leaves the process alone");

    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(1), runner: Vec::new() };
    let refused = session.reconcile(&[Service { readiness: Some(readiness), ..session.script("exec sleep 700") }]).await;
    assert_matches!(refused, Err(ServiceError::NotReady { .. }));
    let ProcessState::Running { pid } = session.status(&job).await?.process else { return Err("the job did not return".into()) };
    let words = session.services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()], &[], Privilege::User).await?;
    assert!(String::from_utf8(words)?.trim().ends_with("sleep 600"), "the earlier program runs again");
    assert_eq!(session.planned(from_ref(&job)).await?, [Action::Unchanged]);

    let prefix = format!("{}-beside.", session.prefix.trim_end_matches('.'));
    let beside = Service { id: ServiceId::new(format!("{prefix}job"), Scope::User), ..session.script("exec sleep 600") };
    let neighbor = async |services: &[Service]| session.services.reconcile(&prefix, services, PARALLEL).await.map_err(first);
    neighbor(from_ref(&beside)).await?;
    let serving = session.status(&beside).await?;
    fs_err::remove_file(session.services.unit_path(&job.id, job.start))?;
    session.reconcile(&[]).await?;
    assert_eq!(session.status(&beside).await?, serving, "a job under a longer name stays");
    neighbor(&[]).await?;
    for owned in [&session.prefix, &prefix] {
        session.services.rotate_logs(owned, Scope::User).await.map_err(first)?;
    }
    assert_eq!(session.status(&job).await?, ServiceStatus::default());
    let left = ["Library/LaunchAgents", "services", "programs", "logs"].map(|folder| fs_err::read_dir(session.home.path().join(folder)).into_iter().flatten().flatten().map(|file| file.path()));
    let left = left.into_iter().flatten().filter(|path| path.extension().is_none_or(|kind| kind != "lock")).collect::<Vec<_>>();
    assert!(left.is_empty(), "{left:?}");
    Ok(())
}

#[tokio::test]
async fn a_job_started_by_hand_stays_loaded_through_a_change_and_a_stop_outlasts_its_process() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let stubborn = |word: &str| Service { start: Activation::OnRequest, ..session.script(&format!("trap '' TERM; echo {word}; while :; do sleep 1; done")) };
    let [job, changed] = ["first", "second"].map(stubborn);
    session.reconcile(from_ref(&job)).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus::default());
    session.services.control(&job.id, Control::Start).await?;
    session.logged(&job, 1).await?;
    session.reconcile(&[changed]).await?;
    assert_eq!(session.logged(&job, 2).await?, ["first", "second"]);
    session.services.control(&job.id, Control::Stop).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus::default());
    session.services.control(&job.id, Control::Start).await?;
    session.logged(&job, 3).await?;
    session.reconcile(&[]).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus::default(), "its removal ends the process somebody started");
    Ok(())
}

#[tokio::test]
async fn a_file_somebody_edited_returns_and_its_job_runs_again() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let job = session.script("echo declared; exec sleep 600");
    session.reconcile(from_ref(&job)).await?;
    session.logged(&job, 1).await?;
    let file = session.services.unit_path(&job.id, job.start);
    let installed = fs_err::read_to_string(&file)?;
    let edited = installed.replace("echo declared", "echo edited");
    assert_ne!(edited, installed);
    fs_err::write(&file, edited)?;
    fs_err::set_permissions(&file, Permissions::from_mode(0o644))?;
    session.reconcile(from_ref(&job)).await?;
    assert_eq!(session.logged(&job, 2).await?, ["declared"; 2]);
    assert_eq!((fs_err::read_to_string(&file)?, fs_err::metadata(&file)?.permissions().mode() & 0o777), (installed, 0o600));
    assert_eq!(session.planned(from_ref(&job)).await?, [Action::Unchanged]);
    Ok(())
}

#[tokio::test]
async fn a_reload_command_runs_as_its_job_does_and_again_for_the_former_file_when_it_fails() -> Result<(), Box<dyn Error>> {
    const SIDE: &str = r#"west "1" \2=3"#;
    const RELOAD: &str = r#"printf '%s\n' "$SIDE|$PWD|$MAINPID|${CARGO_PKG_NAME-}|$(cat settings)" >> "$1/reloads"; ! grep -q broken settings"#;
    let session = Session::new()?;
    let folder = fs_err::canonicalize(session.home.path())?;
    let reload = nev!["/bin/sh".to_owned(), "-c".to_owned(), RELOAD.to_owned(), "sh".to_owned(), folder.display().to_string()];
    let job = |text: &str| Service {
        environment: [("SIDE".to_owned(), SIDE.to_owned())].into(),
        files: [(folder.join("settings"), File { bytes: text.into(), on_change: OnChange::Reload, .. })].into(),
        reload: ServiceReload::Program(Reload::Command(reload.clone())),
        ..session.script("exec sleep 600")
    };
    session.reconcile(&[job("first")]).await?;
    let running = session.status(&job("first")).await?;
    let ProcessState::Running { pid } = running.process else { return Err("the job did not start".into()) };
    session.reconcile(&[job("second")]).await?;
    assert_matches!(session.reconcile(&[job("broken")]).await, Err(ServiceError::Machine(MachineError::Command { .. })));
    assert_eq!(session.status(&job("first")).await?, running, "a reload leaves the process alone");
    let reloads = ["second", "broken", "second"].map(|text| format!("{SIDE}|{}|{pid}||{text}\n", folder.display())).concat();
    assert_eq!(fs_err::read_to_string(folder.join("reloads"))?, reloads);
    Ok(())
}

#[tokio::test]
async fn a_finished_job_does_not_run_again_when_only_its_log_limits_change() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let job = Service { restart: Restart::OnFailure, ..session.script("echo ran") };
    session.reconcile(from_ref(&job)).await?;
    session.ended(&job).await?;
    let limited = Service { logs: Some(Logs::default()), ..job };
    session.reconcile(from_ref(&limited)).await?;
    assert_eq!(session.ended(&limited).await?.process, ProcessState::Ended(ExitStatus::Exited(0)));
    assert_eq!(session.logged(&limited, 1).await?, ["ran"]);
    assert_eq!(session.planned(from_ref(&limited)).await?, [Action::Unchanged]);
    Ok(())
}

#[tokio::test]
async fn a_start_enables_a_disabled_job() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let job = session.script("exec sleep 600");
    session.reconcile(from_ref(&job)).await?;
    session.services.control(&job.id, Control::Disable).await?;
    session.services.control(&job.id, Control::Stop).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus { enabled: Some(false), ..ServiceStatus::default() });
    session.services.control(&job.id, Control::Start).await?;
    let started = session.status(&job).await?;
    assert_matches!(started, ServiceStatus { process: ProcessState::Running { .. }, enabled: None, .. });
    Ok(())
}

#[tokio::test]
async fn a_schedule_waits_for_its_time_and_runs_on_request() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let schedule = Schedule { timing: Timing::Calendar { patterns: nev!["7 5 29 2 *".parse()?], zone: None }, within: Duration::from_mins(1) };
    let job = Service { schedule: Some(schedule), restart: Restart::OnFailure, ..session.script("echo ran") };
    session.reconcile(from_ref(&job)).await?;
    session.ended(&job).await?;
    assert!(!fs_err::exists(session.services.log_path(&job.id))?, "it ran as it was loaded");
    session.services.control(&job.id, Control::Start).await?;
    session.logged(&job, 1).await?;
    session.services.control(&job.id, Control::Stop).await?;
    session.services.control(&job.id, Control::Start).await?;
    assert_eq!(session.logged(&job, 2).await?, ["ran"; 2]);
    Ok(())
}

#[tokio::test]
async fn a_job_of_a_leap_day_runs_at_the_dates_its_patterns_state_alone() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let due = ZonedDateTime::now().checked_add(75.seconds())?.with().second(0).subsec_nanosecond(0).build()?;
    let clock = format!("{} {}", due.minute(), due.hour());
    let (leap, today) = (format!("{clock} 29 2 *").parse::<Cron>()?, format!("{clock} {} {} *", due.day(), due.month()).parse::<Cron>()?);
    let scheduled = |name: &str, patterns| Service {
        id: ServiceId::new(format!("{}{name}", session.prefix), Scope::User),
        schedule: Some(Schedule { timing: Timing::Calendar { patterns, zone: None }, within: Duration::from_mins(1) }),
        ..session.script("echo ran")
    };
    let jobs = [scheduled("elsewhen", nev![leap.clone()]), scheduled("today", nev![leap, today])];
    session.reconcile(&jobs).await?;
    sleep(ZonedDateTime::now().duration_until(&due).try_into()?).await;
    let [elsewhen, today] = &jobs;
    assert_eq!(session.logged(today, 1).await?, ["ran"]);
    session.ended(elsewhen).await?;
    let ran = existing(fs_err::read_to_string(session.services.log_path(&elsewhen.id)))?.unwrap_or_default();
    assert_eq!(ran, "ran\n".repeat(usize::from((due.month(), due.day()) == (2, 29))), "it started on {}", due.date());
    Ok(())
}
