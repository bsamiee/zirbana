use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Manager, ProcessState, ServiceError, ServiceId, ServiceManager, ServiceStatus};
use zirbana_ssh_tests::with_host;
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::fixtures::{PREFIX, first, services};

// --- [FIXTURES] ------------------------------------------------------------------------

fn launchd(machine: Machine) -> ServiceManager { ServiceManager { machine, ..services(Manager::Launchd, Path::new("/Users/dev")) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn launchd_tells_how_each_job_of_an_owner_runs_or_ended() -> Result<(), Box<dyn Error>> {
    let jobs = "PID\tStatus\tLabel\n17473\t1\tcom.apple.Finder\n71692\t2\texample.web\n-\t3\texample.api\n-\t-6\texample.db\n-\t0\texample.seed\n-\t0\texamples.web\n";
    let settings = "disabled services = {\n\t\"example.api\" => enabled\n\t\"example.db\" => disabled\n}\n";
    let reply = move |command: &str| match command {
        "launchctl list" => (0, jobs.into()),
        "launchctl print-disabled gui/501" => (0, settings.into()),
        domain if domain.contains("launchctl print ") => (0, b"gui/501".into()),
        read if read.starts_with("sh -c ") => (0, Vec::new()),
        other => (127, other.into()),
    };
    let read = with_host(reply, async |host| {
        let services = launchd(host.into());
        Ok((services.observe(PREFIX, &[]).await.map_err(first)?.services, services.status(Scope::User, "example.we").await?))
    });
    let want = [
        ("api", ProcessState::Ended(ExitStatus::Exited(3)), None),
        ("db", ProcessState::Ended(ExitStatus::Signalled(6)), Some(false)),
        ("seed", ProcessState::Ended(ExitStatus::Exited(0)), None),
        ("web", ProcessState::Running { pid: const { NonZero::new(71_692).unwrap() } }, None),
    ];
    let want = want.map(|(name, process, enabled)| (ServiceId::new(format!("{PREFIX}{name}"), Scope::User), ServiceStatus { process, enabled, ..ServiceStatus::default() }));
    assert_eq!(read.await?, (BTreeMap::from(want), Some(ServiceStatus::default())));
    Ok(())
}

#[tokio::test]
async fn a_listing_nobody_can_read_is_never_an_absent_service() -> Result<(), Box<dyn Error>> {
    let answered = async |exit: u32, output: &'static str| with_host(move |_| (exit, output.into()), async |host| Ok(launchd(host.into()).status(Scope::System, "example.web").await)).await;
    assert_matches!(answered(0, "PID\tStatus\tLabel\n-\tunknown\texample.web\n").await?, Err(ServiceError::Machine(MachineError::Malformed { .. })));
    assert_matches!(answered(5, "denied").await?, Err(ServiceError::Machine(MachineError::Command { source: CommandError { status: ExitStatus::Exited(5), .. }, .. })));
    Ok(())
}
