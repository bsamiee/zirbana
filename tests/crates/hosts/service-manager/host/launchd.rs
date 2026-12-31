use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::slice::from_ref;
use core::time::Duration;
use std::process::{Command, id};

use croner::Cron;
use jiff::{ToSpan, ZonedDateTime};
use nonempty_collections::nev;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::{Check, Logs, OnChange, Reload, Restart, Scope, ServiceReload, Stop};
use zirbana_service_manager::{Activation, Control, File, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing, Trigger};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{DEADLINE, NOTHING, pending, settles};
use crate::fixtures::{first, folders};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Session {
    home: TempDir,
    prefix: String,
    services: ServiceManager,
}

impl Session {
    fn new() -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new()?;
        let root = home.path().to_owned();
        let folders = folders(root.clone());
        Ok(Self { home, prefix: format!("probe.{}.", id()), services: ServiceManager::new(Machine::LOCAL, root, folders.clone(), folders) })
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

    async fn reconcile(&self, services: &[Service]) -> Result<(), ServiceError> { self.services.group(&self.prefix).reconcile(services).await.map_err(first) }

    async fn pending(&self, services: &[Service]) -> Result<[Vec<String>; 2], ServiceError> { pending(self.services.group(&self.prefix), services).await }

    async fn status(&self, service: &Service) -> Result<ServiceStatus, ServiceError> { self.services.status(&service.id).await.map(Option::unwrap_or_default) }

    async fn ended(&self, service: &Service) -> Result<ServiceStatus, Box<dyn Error>> { Ok(timeout(DEADLINE, self.services.wait_until_ended(&service.id)).await??) }

    async fn logs(&self, service: &Service, lines: &[&str]) -> Result<(), Box<dyn Error>> {
        let want = lines.iter().map(|line| format!("{line}\n")).collect::<String>();
        settles(&want, async || Ok(fs_err::read_to_string(self.services.log_path(&service.id)).unwrap_or_default())).await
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
    let job = session.script("echo former; exec sleep 600");
    session.reconcile(from_ref(&job)).await?;
    let running = session.status(&job).await?;
    assert_matches!(running.process, ProcessState::Running { .. });
    session.reconcile(from_ref(&job)).await?;
    assert_eq!(session.status(&job).await?, running, "a second apply leaves the process alone");

    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(1), .. };
    let next = Service { trigger: Trigger::Continuous { readiness: Some(readiness), .. }, ..session.script("echo next; exec sleep 700") };
    assert_matches!(session.reconcile(&[next]).await, Err(ServiceError::NotReady { .. }));
    session.logs(&job, &["former", "next", "former"]).await?;
    assert_eq!(session.pending(from_ref(&job)).await?, NOTHING);

    fs_err::remove_file(session.home.path().join(format!("Library/LaunchAgents/{}.plist", job.id.name)))?;
    session.reconcile(&[]).await?;
    session.services.rotate_logs(&session.prefix, Scope::User).await.map_err(first)?;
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
    session.logs(&job, &["first"]).await?;
    session.reconcile(&[changed]).await?;
    session.logs(&job, &["first", "second"]).await?;
    session.services.control(&job.id, Control::Disable).await?;
    session.services.control(&job.id, Control::Stop).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus { enabled: Some(false), ..ServiceStatus::default() });
    session.services.control(&job.id, Control::Start).await?;
    session.logs(&job, &["first", "second", "second"]).await?;
    assert_matches!(session.status(&job).await?, ServiceStatus { process: ProcessState::Running { .. }, enabled: None, .. }, "a start enables a disabled job");
    session.reconcile(&[]).await?;
    assert_eq!(session.status(&job).await?, ServiceStatus::default(), "its removal ends the process somebody started");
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
        trigger: Trigger::Continuous { reload: ServiceReload::Program(Reload::Command(reload.clone())), .. },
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
async fn a_job_runs_again_after_a_failure_and_once_it_finished_not_for_its_log_limits() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let job = Service { trigger: Trigger::Continuous { restart: Restart::OnFailure, .. }, ..session.script("echo ran; ! mkdir failed 2>/dev/null") };
    session.reconcile(from_ref(&job)).await?;
    session.logs(&job, &["ran"; 2]).await?;
    session.ended(&job).await?;
    let limited = Service { logs: Some(Logs::default()), ..job };
    session.reconcile(from_ref(&limited)).await?;
    assert_eq!(session.ended(&limited).await?.process, ProcessState::Ended(ExitStatus::Exited(0)));
    session.logs(&limited, &["ran"; 2]).await?;
    assert_eq!(session.pending(from_ref(&limited)).await?, NOTHING);
    Ok(())
}

#[tokio::test]
async fn a_schedule_runs_at_its_time_and_on_request_and_repeats_a_run_that_took_too_long() -> Result<(), Box<dyn Error>> {
    let session = Session::new()?;
    let due = ZonedDateTime::now().checked_add(75.seconds())?.with().second(0).subsec_nanosecond(0).build()?;
    let clock = format!("{} {}", due.minute(), due.hour());
    let patterns = nev![format!("{clock} 29 2 *").parse::<Cron>()?, format!("{clock} {} {} *", due.day(), due.month()).parse()?];
    let schedule = Schedule { timing: Timing::Calendar { patterns, zone: None }, within: Duration::from_secs(2) };
    let job = Service { trigger: Trigger::Schedule { schedule, retries: true }, ..session.script("echo ran; exec sleep 600") };
    session.reconcile(from_ref(&job)).await?;
    session.ended(&job).await?;
    assert!(!fs_err::exists(session.services.log_path(&job.id))?, "it ran as it was loaded");
    sleep(ZonedDateTime::now().duration_until(&due).try_into()?).await;
    session.logs(&job, &["ran"]).await?;
    assert_eq!(session.ended(&job).await?.process, ProcessState::Ended(ExitStatus::Signalled(14)), "`ALRM` says that its time was over");
    session.logs(&job, &["ran"; 2]).await?;
    session.services.control(&job.id, Control::Stop).await?;
    session.services.control(&job.id, Control::Start).await?;
    session.logs(&job, &["ran"; 3]).await
}
