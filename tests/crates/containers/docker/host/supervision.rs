use core::{assert_matches, num::NonZero, pin::pin, time::Duration};
use std::{io, sync::Arc};

use http::{Method, Uri};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::{self, timeout};
use uuid::Uuid;
use zirbana_docker::containers::Exit;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::supervision::{self, Dispatch};
use zirbana_docker::{Docker, DockerError, Host};
use zirbana_docker_tests::engine_socket;
use zirbana_faults::{Fault, Pause, wire};

use super::{BOUND, ENDING, Outcome, echoing, engine, project, removed, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Run {
    exit: Exit,
    ended: Timestamp,
    timed_out: bool,
    output: Result<String, DockerError>,
}

fn exited(outcome: supervision::Outcome) -> Outcome<Run> {
    match outcome {
        supervision::Outcome::Exited { exit, at, timed_out, output } => Ok(Run { exit, ended: at, timed_out, output }),
        other => Err(format!("an exit was expected: {other:?}").into()),
    }
}

async fn start() -> Result<Dispatch, DockerError> { Ok(Dispatch::Start) }

async fn unasked() -> Result<Dispatch, DockerError> { Err(io::Error::from(io::ErrorKind::AlreadyExists).into()) }

pub(super) fn is_start(method: &Method, uri: &Uri) -> bool { *method == Method::POST && uri.path().ends_with("/start") }

fn is_inspection(method: &Method, uri: &Uri) -> bool { *method == Method::GET && uri.path().ends_with("/json") }

fn is_kill(method: &Method, uri: &Uri) -> bool { *method == Method::POST && uri.path().ends_with("/kill") }

async fn elapse(duration: Duration) {
    time::pause();
    time::advance(duration + Duration::from_millis(1)).await;
    time::resume();
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn automatic_removal_preserves_both_streams_including_trailing_whitespace() -> Outcome<()> {
    let (docker, project) = (engine()?, project("capture")?);
    let [stdout, stderr] = [" \t\n\n", "\t \n\n"].map(|suffix| format!("{}{suffix}", Uuid::new_v4()));
    let status = 37;
    let body = json!({
        "Entrypoint": ["sh", "-c", "printf %s \"$1\"; printf %s \"$2\" >&2; exit \"$3\"", "command", stdout, stderr, status.to_string()],
        "HostConfig": { "AutoRemove": true }
    });
    let id = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    let bound = NonZero::new(stdout.len()).ok_or("empty command input")?;
    let run = exited(timeout(ENDING, docker.supervise(&id, None, bound, start)).await??)?;
    removed(&docker, &id).await?;
    let output = run.output?;
    let mut received = <[_; 2]>::from(output.as_bytes().split_at_checked(bound.get()).ok_or("lost the first stream")?);
    let mut expected = [stdout.as_bytes(), stderr.as_bytes()];
    received.sort_unstable();
    expected.sort_unstable();
    assert_eq!((run.exit, run.timed_out, received), (Exit { status, cause: None }, false, expected), "command {id}");
    Ok(())
}

#[tokio::test]
async fn automatic_removal_keeps_whole_characters_at_both_output_limits() -> Outcome<()> {
    let (docker, project) = (engine()?, project("capture")?);
    let (first, middle, last) = ("first", "λ omitted λ", "end\n\n");
    let bound = NonZero::new(first.len() + 1).ok_or("empty command input")?;
    let body = json!({
        "Entrypoint": ["sh", "-c", "printf %s \"$1\"", "command", format!("{first}{middle}{last}")],
        "HostConfig": { "AutoRemove": true }
    });
    let id = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    let run = exited(timeout(ENDING, docker.supervise(&id, None, bound, start)).await??)?;
    removed(&docker, &id).await?;
    assert_eq!(run.output?, format!("{first}\n[{} bytes omitted]\n{last}", middle.len()), "command {id}");
    Ok(())
}

#[tokio::test]
async fn a_command_that_succeeded_and_is_gone_before_the_decision_to_retire_it_keeps_its_exit() -> Outcome<()> {
    let (docker, project) = (engine()?, project("retire")?);
    let body = json!({ "Entrypoint": ["true"], "HostConfig": { "AutoRemove": true } });
    let id = docker.create(&with_settings(echoing(&project, "run"), body)?).await?;
    let retire = async || {
        docker.launch(&id).await?;
        removed(&docker, &id).await.map_err(|error| io::Error::other(error.to_string()))?;
        Ok::<_, DockerError>(Dispatch::Retire)
    };
    let run = exited(timeout(ENDING, docker.supervise(&id, None, BOUND, retire)).await??)?;
    assert_eq!((run.exit, run.timed_out), (Exit { status: 0, cause: None }, false), "retiring {id}");
    Ok(())
}

#[rstest]
#[case::start(Pause::after(0), is_start)]
#[case::second_inspection(Pause::before(1), is_inspection)]
#[tokio::test]
async fn a_command_expires_while_docker_replies_are_outstanding(#[case] pause: Pause, #[case] request: fn(&Method, &Uri) -> bool) -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("deadline")?, TempDir::new_in("/tmp")?);
    let spec = with_settings(echoing(&project, "run"), json!({ "HostConfig": { "AutoRemove": true } }))?;
    let id = docker.create(&spec).await?;
    let socket = home.path().join("command");
    let _wire = wire::http(&socket, engine_socket()?, &pause.point, request)?;
    let worker = Docker::connect(Host::socket(&socket))?;
    let mut supervision = pin!(worker.supervise(&id, Some(ENDING), BOUND, start));
    let _unanswered = timeout(ENDING, pause.during(&mut supervision)).await??;
    assert_matches!(docker.container(&id).await?, Some(held) if held.is_running(), "command {id}");
    elapse(ENDING).await;
    let run = exited(timeout(ENDING, supervision).await??)?;
    removed(&docker, &id).await?;
    assert_eq!((run.exit, run.timed_out), (Exit { status: 137, cause: None }, true), "command {id}");
    Ok(())
}

#[tokio::test]
async fn losing_both_the_start_and_inspection_replies_preserves_the_deadline() -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("lost")?, TempDir::new_in("/tmp")?);
    let spec = with_settings(echoing(&project, "run"), json!({ "HostConfig": { "AutoRemove": true } }))?;
    let id = docker.create(&spec).await?;
    let opening = home.path().join("start");
    let inspect = home.path().join("inspect");
    let stop = home.path().join("kill");
    let launch = Fault::LostReply.at(0);
    let observation = Fault::LostReply.at(1);
    let kill = Pause::before(0);
    let _start = wire::http(&opening, engine_socket()?, &launch, is_start)?;
    let _inspect = wire::http(&inspect, &opening, &observation, is_inspection)?;
    let _kill = wire::http(&stop, &inspect, &kill.point, is_kill)?;
    let worker = Docker::connect(Host::socket(&stop))?;
    let mut supervision = pin!(worker.supervise(&id, Some(ENDING), BOUND, start));
    let after_loss = async {
        observation.reached().await;
        docker.container(&id).await
    };
    tokio::select! {
        biased;
        result = &mut supervision => return Err(format!("supervision of {id} ended before expiry: {result:?}").into()),
        observed = timeout(ENDING, after_loss) => assert_matches!(observed??, Some(held) if held.is_running(), "command {id} after both lost replies"),
    }
    assert_eq!((launch.is_reached(), kill.point.is_reached()), (true, false), "lost replies before the kill of {id}");
    elapse(ENDING).await;
    timeout(ENDING, kill.during(&mut supervision)).await??.resume();
    let run = exited(timeout(ENDING, supervision).await??)?;
    removed(&docker, &id).await?;
    assert_eq!((launch.calls(), run.exit, run.timed_out), (1, Exit { status: 137, cause: None }, true), "lost replies for {id}");
    Ok(())
}

#[tokio::test]
async fn a_start_held_until_expiry_cannot_launch_the_command_later() -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("pending")?, TempDir::new_in("/tmp")?);
    let id = docker.create(&echoing(&project, "run")).await?;
    let socket = home.path().join("start");
    let launch = Pause::before(0);
    let starts = Arc::clone(&launch.point);
    let _wire = wire::http(&socket, engine_socket()?, &starts, is_start)?;
    let worker = Docker::connect(Host::socket(&socket))?;
    let mut supervision = pin!(worker.supervise(&id, Some(ENDING), BOUND, start));
    let launch = timeout(ENDING, launch.during(&mut supervision)).await??;
    elapse(ENDING).await;
    let result = timeout(ENDING, supervision).await;
    launch.resume();
    assert_eq!(starts.calls(), 1, "held start for {id}");
    assert_matches!((result??, docker.container(&id).await?), (supervision::Outcome::Retired, None), "held start for {id}");
    Ok(())
}

#[tokio::test]
async fn a_lost_kill_reply_preserves_the_exit_after_automatic_removal() -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("kill")?, TempDir::new_in("/tmp")?);
    let spec = with_settings(echoing(&project, "run"), json!({ "HostConfig": { "AutoRemove": true } }))?;
    let id = docker.create(&spec).await?;
    let socket = home.path().join("kill");
    let inspect = home.path().join("inspect");
    let (kill, started) = (Pause::after(0), Pause::before(1));
    let _wire = wire::http(&socket, engine_socket()?, &kill.point, is_kill)?;
    let _inspect = wire::http(&inspect, &socket, &started.point, is_inspection)?;
    let worker = Docker::connect(Host::socket(&inspect))?;
    let mut running = pin!(worker.supervise(&id, Some(ENDING), BOUND, start));
    let _uninspected = timeout(ENDING, started.during(&mut running)).await??;
    elapse(ENDING).await;
    let _unconfirmed = timeout(ENDING, kill.during(&mut running)).await??;
    removed(&docker, &id).await?;
    elapse(Limits { .. }.within).await;
    let run = exited(timeout(ENDING, running).await??)?;
    assert_eq!((run.exit, run.timed_out), (Exit { status: 137, cause: None }, true), "command {id}");
    Ok(())
}

#[rstest]
#[case::after_deadline(Some(ENDING))]
#[case::without_deadline(None)]
#[tokio::test]
async fn a_held_exit_reply_keeps_the_recorded_duration(#[case] within: Option<Duration>) -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("timely")?, TempDir::new_in("/tmp")?);
    let id = docker.create(&echoing(&project, "run")).await?;
    docker.launch(&id).await?;
    let socket = home.path().join("wait");
    let wait = Pause::before(0);
    let _wire = wire::http(&socket, engine_socket()?, &wait.point, |method, uri| *method == Method::POST && uri.path().ends_with("/wait"))?;
    let worker = Docker::connect(Host::socket(&socket))?;
    let resume = async |engine: &Docker| engine.supervise(&id, within, BOUND, unasked).await;
    let mut running = pin!(resume(&worker));
    let wait = timeout(ENDING, wait.during(&mut running)).await??;
    docker.kill(&id).await?;
    let exit = docker.wait_exit(&id, None).await?;
    elapse(ENDING).await;
    let result = timeout(ENDING, running).await;
    wait.resume();
    let first = exited(result??)?;
    let retained = exited(resume(&docker).await?)?;
    docker.remove_stopped(&id).await?;
    assert_eq!((first.exit, first.timed_out, first.ended), (exit.clone(), false, retained.ended), "delayed exit for {id}");
    assert_eq!((retained.exit, retained.timed_out), (exit, false), "recovered exit for {id}");
    Ok(())
}

#[tokio::test]
async fn unreadable_logs_leave_the_recorded_exit_available() -> Outcome<()> {
    let (docker, project, home) = (engine()?, project("unreadable")?, TempDir::new_in("/tmp")?);
    let id = docker.create(&echoing(&project, "run")).await?;
    docker.launch(&id).await?;
    docker.kill(&id).await?;
    let exit = docker.wait_exit(&id, None).await?;
    let socket = home.path().join("logs");
    let logs = Pause::before(0);
    let _wire = wire::http(&socket, engine_socket()?, &logs.point, |method, uri| *method == Method::GET && uri.path().ends_with("/logs"))?;
    let worker = Docker::connect(Host::socket(&socket))?;
    let mut recovering = pin!(worker.supervise(&id, None, BOUND, unasked));
    let _unread = timeout(ENDING, logs.during(&mut recovering)).await??;
    elapse(Limits { .. }.within).await;
    let run = exited(timeout(ENDING, recovering).await??)?;
    docker.remove_stopped(&id).await?;
    assert_eq!((run.exit, run.timed_out), (exit, false), "command {id}");
    assert_matches!(run.output, Err(DockerError::TimedOut { .. }), "logs for {id}");
    Ok(())
}

#[tokio::test]
async fn resuming_supervision_of_an_overdue_command_kills_it_once_and_recovers_the_exit() -> Outcome<()> {
    let (docker, project) = (engine()?, project("overdue")?);
    let id = docker.create(&echoing(&project, "run")).await?;
    docker.launch(&id).await?;
    let cleanup = docker.remove_stopped(&id).await;
    let resume = async || exited(timeout(ENDING, docker.supervise(&id, Some(Duration::ZERO), BOUND, unasked)).await??);
    let (first, recovered) = (resume().await?, resume().await?);
    docker.remove_stopped(&id).await?;
    assert_matches!(cleanup, Err(refusal) if refusal.status() == Some(409), "running command {id}");
    let killed = Exit { status: 137, cause: None };
    assert_eq!((first.exit, first.timed_out, recovered.exit, recovered.timed_out), (killed.clone(), true, killed, true), "command {id}");
    Ok(())
}

#[tokio::test]
async fn a_refused_start_keeps_its_reason_until_the_command_is_started_again() -> Outcome<()> {
    let (docker, project) = (engine()?, project("refused")?);
    let request = with_settings(echoing(&project, "run"), json!({ "Entrypoint": [format!("/{}", Uuid::new_v4())] }))?;
    let id = docker.create(&request).await?;
    let first = timeout(ENDING, docker.supervise(&id, None, BOUND, start)).await??;
    let recovered = timeout(ENDING, docker.supervise(&id, None, BOUND, async || Ok::<_, DockerError>(Dispatch::Retire))).await??;
    let repeated = timeout(ENDING, docker.supervise(&id, None, BOUND, start)).await??;
    docker.remove_stopped(&id).await?;
    let reasons = [first, recovered, repeated].map(|outcome| match outcome {
        supervision::Outcome::Refused { reason } => Ok(reason),
        other => Err(format!("{other:?}")),
    });
    let [first, recovered, repeated] = &reasons;
    assert_matches!(first, Ok(reason) if !reason.is_empty(), "refusal of {id}");
    assert_eq!([recovered, repeated], [first; 2], "refusal of {id}");
    Ok(())
}
