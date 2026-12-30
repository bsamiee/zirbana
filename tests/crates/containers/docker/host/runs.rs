use core::{assert_matches, num::NonZero};

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_docker::containers::Exit;
use zirbana_docker::containers::runs::{Run, Stage};
use zirbana_docker::containers::supervision::{self, Dispatch};
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Fault, wire};
use zirbana_machine::{Machine, Privilege};

use super::supervision::is_start;
use super::{ENDING, Outcome, echoing, engine, project, run_program, with_settings};

// --- [VALUES] --------------------------------------------------------------------------

const OUTPUT: NonZero<usize> = NonZero::new(1024).unwrap();

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_single_container_brings_the_network_of_its_project_to_an_engine_that_never_had_one() -> Outcome<()> {
    let (docker, project) = (engine()?, project("joined")?);
    let network = project.network().name;
    let joining = json!({ "NetworkingConfig": { "EndpointsConfig": { (network.clone()): {} } } });
    let container = docker.create(&with_settings(echoing(&project, "web"), joining)?).await?;
    docker.launch(&container).await?;
    let is_running = docker.container(&container).await?.is_some_and(|held| held.is_running());
    assert_eq!((docker.network(&network).await?.is_some(), is_running), (true, true));
    Ok(())
}

#[rstest]
#[case::before_docker_was_asked(Fault::CrashBefore)]
#[case::after_docker_started_it(Fault::CrashAfter)]
#[tokio::test]
async fn a_command_runs_at_most_once_and_the_next_supervisor_records_how_it_ended(#[case] fault: Fault) -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("resumed")?, TempDir::new_in("/tmp")?);
    let (machine, privilege) = (&Machine::LOCAL, Privilege::User);
    let (text, status) = (Uuid::new_v4().to_string(), 37);
    let body = json!({ "Entrypoint": ["sh", "-c", "echo \"$1\"; exit \"$2\"", "command", text, status.to_string()] });
    let container = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    let (run, socket, point) = (Run { folder: home.path().join("run"), container }, home.path().join("start"), fault.at(0));
    let _wire = wire::http(&socket, engine_socket()?, &point, is_start)?;
    assert_eq!(run.prepare(machine, privilege, Dispatch::Start).await?, Stage::Ready, "{point}");
    let first = Docker::connect(Host::socket(&socket))?;
    assert_matches!(timeout(ENDING, run_program(&point, run.supervise(&first, None, OUTPUT))).await??, None, "{point}");
    assert_eq!(run.withdraw(machine, privilege).await?, Stage::Started, "a recorded start cannot be withdrawn, {point}");

    timeout(ENDING, run.supervise(&docker, None, OUTPUT)).await??;
    let stage = run.stage(machine, privilege).await?;
    docker.remove_stopped(&run.container).await?;
    match fault {
        Fault::CrashBefore => assert_eq!(stage, Stage::Ended(supervision::Outcome::Retired), "{point}"),
        _ => assert_matches!(&stage, Stage::Ended(supervision::Outcome::Exited { exit: Exit { status: 37, .. }, timed_out: false, output: Ok(output), .. }) if output.trim_end() == text, "{point}"),
    }
    run.supervise(&docker, None, OUTPUT).await?;
    assert_eq!(run.stage(machine, privilege).await?, stage, "a later supervisor leaves the outcome, {point}");
    run.remove(machine, privilege).await?;
    assert_eq!(run.stage(machine, privilege).await?, Stage::Absent, "{point}");
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_run_never_starts() -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("withdrawn")?, TempDir::new_in("/tmp")?);
    let (machine, privilege) = (&Machine::LOCAL, Privilege::User);
    let run = Run { folder: home.path().join("run"), container: docker.create(&echoing(&project, "run")).await? };
    run.prepare(machine, privilege, Dispatch::Start).await?;
    assert_eq!(run.withdraw(machine, privilege).await?, Stage::Withdrawn);
    assert_eq!(run.prepare(machine, privilege, Dispatch::Start).await?, Stage::Withdrawn, "a repeated request changes no decision");
    timeout(ENDING, run.supervise(&docker, None, OUTPUT)).await??;
    let started = docker.container(&run.container).await?.map(|held| held.started);
    docker.remove_stopped(&run.container).await?;
    assert_eq!((run.stage(machine, privilege).await?, started), (Stage::Withdrawn, Some(None)));
    Ok(())
}
