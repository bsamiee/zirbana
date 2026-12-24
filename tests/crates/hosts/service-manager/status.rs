use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::path::Path;

use rstest::rstest;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Manager, ProcessState, ServiceError, ServiceManager, ServiceStatus};
use zirbana_ssh_tests::with_host;
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::fixtures::{PREFIX, SYNC, home, services};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn answered(exit: u32, output: &str) -> Result<Result<ServiceStatus, ServiceError>, Box<dyn Error>> {
    let output = output.as_bytes().to_vec();
    with_host(
        move |_| (exit, output.clone()),
        async |host| {
            let services = ServiceManager { machine: Machine::from(host), ..services(Manager::Launchd, Path::new(home(Manager::Launchd))) };
            Ok(services.status(Scope::System, SYNC).await.map(Option::unwrap_or_default))
        },
    )
    .await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::job_running_beside_a_failed_run("71692\t2\texample.sync", ProcessState::Running { pid: const { NonZero::new(71_692).unwrap() } })]
#[case::job_exited_three("-\t3\texample.sync", ProcessState::Ended(ExitStatus::Exited(3)))]
#[case::job_aborted("-\t-6\texample.sync", ProcessState::Ended(ExitStatus::Signalled(6)))]
#[case::job_of_a_longer_name("71692\t0\texample.sync-other", ProcessState::NotLoaded)]
#[tokio::test]
async fn a_status_tells_a_running_exited_signalled_and_unloaded_job_apart(#[case] job: &str, #[case] want: ProcessState) -> Result<(), Box<dyn Error>> {
    assert_eq!(answered(0, &format!("PID\tStatus\tLabel\n-\t0\tcom.apple.Finder\n{job}\n")).await??, ServiceStatus { process: want, ..ServiceStatus::default() });
    Ok(())
}

#[tokio::test]
async fn an_unreadable_listing_fails_with_its_line() -> Result<(), Box<dyn Error>> {
    assert_matches!(answered(0, "PID\tStatus\tLabel\n-\tunknown\texample.sync\n").await?, Err(ServiceError::Machine(MachineError::Malformed { subject, .. })) if subject.contains("-\tunknown\texample.sync"));
    assert_matches!(answered(5, "denied").await?, Err(ServiceError::Machine(MachineError::Command { source: CommandError { status: ExitStatus::Exited(5), .. }, .. })));
    Ok(())
}

#[tokio::test]
async fn launchd_observation_keeps_the_loaded_labels_of_its_prefix_and_marks_the_disabled_one() -> Result<(), Box<dyn Error>> {
    let jobs = "PID\tStatus\tLabel\n17473\t1\tcom.apple.Finder\n-\t0\texample.sync\n20474\t-1\texample.idler\n-\t0\texample.idler-old\n-\t0\texample.stray\n-\t0\texamples.sync\n";
    let settings = "disabled services = {\n\t\"example.stray\" => enabled\n\t\"example.idler\" => disabled\n}\n";
    let reply = move |command: &str| match command {
        "launchctl list" => (0, jobs.as_bytes().to_vec()),
        "launchctl print-disabled gui/501" => (0, settings.as_bytes().to_vec()),
        domain if domain.contains("launchctl print ") => (0, b"gui/501".to_vec()),
        read if read.starts_with("sh -c ") => (0, Vec::new()),
        other => (127, other.as_bytes().to_vec()),
    };
    with_host(reply, async |host| {
        let services = ServiceManager { machine: Machine::from(host), ..services(Manager::Launchd, Path::new("/Users/dev")) };
        let observed = services.observe(PREFIX, &[]).await.map_err(|failures| failures.first().to_string())?;
        let enabled = observed.services.into_iter().map(|(id, status)| (id.scope, id.name, status.enabled)).collect::<Vec<_>>();
        assert_eq!(enabled, [("idler", Some(false)), ("idler-old", None), ("stray", None), ("sync", None)].map(|(name, state)| (Scope::User, format!("{PREFIX}{name}"), state)));
        Ok(())
    })
    .await
}
