use core::{assert_matches, num::NonZero, pin::pin, time::Duration};
use std::{io, sync::Arc};

use rstest::rstest;
use serde_json::{Value, json, value};
use tempfile::TempDir;
use tokio::time::{self, timeout};
use uuid::Uuid;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::runs::{Run, Stage};
use zirbana_docker::containers::supervision::{self, Dispatch};
use zirbana_docker::containers::{Exit, Revision, exec::Limits};
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_machine::{Machine, Privilege};
use zirbana_registry::sha256;

use super::{ENDING, Outcome, archive, behind, echoing, on, project, removed, run_program, with_settings};

// --- [VALUES] --------------------------------------------------------------------------

const OUTPUT: NonZero<usize> = NonZero::new(1024).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

struct Supervised {
    engine: ProjectClient,
    id: String,
}

impl Supervised {
    async fn new(settings: Value) -> Outcome<Self> {
        let engine = project("supervision")?;
        let id = engine.create(&with_settings(echoing(&engine.project, "run"), settings)?).await?;
        Ok(Self { engine, id })
    }

    async fn removing_itself() -> Outcome<Self> { Self::new(json!({ "HostConfig": { "AutoRemove": true } })).await }

    async fn supervised(&self, limit: Option<Duration>, each_end: NonZero<usize>, before_start: impl AsyncFnOnce() -> Result<Dispatch, DockerError>) -> Outcome<supervision::Outcome> {
        Ok(timeout(ENDING, self.engine.supervise(&self.id, limit, each_end, before_start)).await??)
    }
}

async fn start() -> Result<Dispatch, DockerError> { Ok(Dispatch::Start) }

async fn unasked() -> Result<Dispatch, DockerError> { Err(io::Error::from(io::ErrorKind::AlreadyExists).into()) }

async fn elapse(duration: Duration) {
    time::pause();
    time::advance(duration + Duration::from_millis(1)).await;
    time::resume();
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RUNS]

#[rstest]
#[case::before_docker_was_asked(Fault::CrashBefore, false)]
#[case::after_docker_started_it(Fault::CrashAfter, true)]
#[tokio::test]
async fn a_stored_command_runs_at_most_once_and_the_next_supervisor_records_how_it_ended(#[case] fault: Fault, #[case] is_started: bool) -> Outcome<()> {
    let (engine, home) = (project("resumed")?, TempDir::new_in("/tmp")?);
    let (machine, privilege) = (&Machine::LOCAL, Privilege::User);
    let [key, token] = [(); 2].map(|()| Uuid::new_v4().to_string());
    let program = b"cat /etc/key; printf %s \"$TOKEN\"; exit 37";
    let revision = Revision::new(home.path(), sha256(program));
    fs_err::write(&revision.archive, archive(&[("app/main", Some(program))])?)?;
    let declared = ContainerSpec {
        uploads: vec![Upload { path: "/etc/key".to_owned(), bytes: key.clone().into_bytes().into(), .. }],
        revision: Some(revision),
        ..with_settings(
            echoing(&engine.project, "web"),
            json!({ "Entrypoint": ["sh", "/app/main"], "Env": [format!("TOKEN={token}")], "HostConfig": { "RestartPolicy": { "Name": "unless-stopped" } } }),
        )?
    };
    let stored = ContainerSpec::deserialize(ContainerSpec::serialize(&declared, value::Serializer)?)?;
    let container = engine.create(&stored.invocation(&engine.project, engine.project.container_name("run"), [])).await?;

    let (run, point) = (Run { folder: home.path().join("run"), container }, fault.at(0));
    let (first, _wire) = behind(&engine, &point, on("/start"))?;
    assert_eq!(run.prepare(machine, privilege, Dispatch::Start).await?, Stage::Ready, "{point}");
    assert_matches!(timeout(ENDING, run_program(&point, run.supervise(&first, None, OUTPUT))).await??, None, "{point}");
    assert_eq!(run.withdraw(machine, privilege).await?, Stage::Started, "a recorded start cannot be withdrawn, {point}");

    timeout(ENDING, run.supervise(&engine, None, OUTPUT)).await??;
    let stage = run.stage(machine, privilege).await?;
    engine.remove_stopped(&run.container).await?;
    let printed = match &stage {
        Stage::Ended(supervision::Outcome::Retired) => None,
        Stage::Ended(supervision::Outcome::Exited { exit: Exit { status: 37, .. }, timed_out: false, output: Ok(output), .. }) => Some(output.clone()),
        other => return Err(format!("{other:?} after {point}").into()),
    };
    assert_eq!(printed, is_started.then(|| format!("{key}{token}")), "{point}");
    run.supervise(&engine, None, OUTPUT).await?;
    assert_eq!(run.stage(machine, privilege).await?, stage, "a later supervisor leaves the outcome, {point}");
    run.remove(machine, privilege).await?;
    assert_eq!(run.stage(machine, privilege).await?, Stage::Absent, "{point}");
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_run_never_starts() -> Outcome<()> {
    let (Supervised { engine, id }, home) = (Supervised::new(json!({})).await?, TempDir::new_in("/tmp")?);
    let (machine, privilege, run) = (&Machine::LOCAL, Privilege::User, Run { folder: home.path().join("run"), container: id });
    run.prepare(machine, privilege, Dispatch::Start).await?;
    assert_eq!(run.withdraw(machine, privilege).await?, Stage::Withdrawn);
    assert_eq!(run.prepare(machine, privilege, Dispatch::Start).await?, Stage::Withdrawn, "a repeated request changes no decision");
    timeout(ENDING, run.supervise(&engine, None, OUTPUT)).await??;
    let started = engine.container(&run.container).await?.map(|held| held.started);
    assert_eq!((run.stage(machine, privilege).await?, started), (Stage::Withdrawn, Some(None)));
    Ok(())
}

// --- [OUTPUT]

#[rstest]
#[case::whole_up_to_twice_the_limit(["out \t\n\n", "err\t \n\n"], 7, &["out \t\n\nerr\t \n\n", "err\t \n\nout \t\n\n"])]
#[case::without_the_characters_in_its_middle(["firstλ omitted λend\n\n", ""], 6, &["first\n[13 bytes omitted]\nend\n\n"])]
#[tokio::test]
async fn automatic_removal_preserves_the_output_of_both_streams(#[case] printed: [&str; 2], #[case] each_end: usize, #[case] want: &[&str]) -> Outcome<()> {
    let ([stdout, stderr], script) = (printed, "printf %s \"$1\"; printf %s \"$2\" >&2; exit 37");
    let run = Supervised::new(json!({ "Entrypoint": ["sh", "-c", script, "command", stdout, stderr], "HostConfig": { "AutoRemove": true } })).await?;
    let ended = run.supervised(None, each_end.try_into()?, start).await?;
    removed(&run.engine, &run.id).await?;
    assert_matches!(ended, supervision::Outcome::Exited { exit: Exit { status: 37, cause: None }, timed_out: false, output: Ok(output), .. } if want.contains(&output.as_str()));
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::to_a_start_it_never_got(vec![(Pause::before(0).point, "/start")], None)]
#[case::to_its_start(vec![(Pause::after(0).point, "/start")], Some(137))]
#[case::to_its_inspection(vec![(Pause::before(1).point, "/json")], Some(137))]
#[case::to_both_and_lost_them(vec![(Fault::LostReply.at(0), "/start"), (Fault::LostReply.at(1), "/json")], Some(137))]
#[tokio::test]
async fn a_command_ends_at_its_deadline_while_docker_owes_a_reply(#[case] owed: Vec<(Arc<Failpoint>, &'static str)>, #[case] killed: Option<u32>) -> Outcome<()> {
    let run = Supervised::removing_itself().await?;
    let (worker, _wires) = owed.iter().try_fold((run.engine.clone(), Vec::new()), |(engine, mut wires), (point, request)| {
        let (worker, wire) = behind(&engine, point, on(request))?;
        wires.push(wire);
        Outcome::Ok((worker, wires))
    })?;
    let mut supervision = pin!(worker.supervise(&run.id, Some(ENDING), OUTPUT, start));
    let unanswered = async {
        for (point, _) in &owed {
            point.reached().await;
        }
        run.engine.container(&run.id).await
    };
    tokio::select! {
        biased;
        ended = &mut supervision => return Err(format!("the supervision ended before the deadline: {ended:?}").into()),
        held = timeout(ENDING, unanswered) => assert_eq!(held??.map(|held| held.is_running()), Some(killed.is_some())),
    }
    elapse(ENDING).await;
    let ended = match timeout(ENDING, supervision).await?? {
        supervision::Outcome::Exited { exit: Exit { status, cause: None }, timed_out: true, .. } => Some(status),
        supervision::Outcome::Retired => None,
        other => return Err(format!("{other:?} at the deadline").into()),
    };
    removed(&run.engine, &run.id).await?;
    assert_eq!(ended, killed, "the end of a container that no later start can find");
    assert!(owed.iter().all(|(point, request)| *request != "/start" || point.calls() == 1), "the start is sent once");
    Ok(())
}

#[rstest]
#[case::and_answers(Failpoint::off())]
#[case::and_its_answer_is_lost(Fault::LostReply.at(0))]
#[tokio::test]
async fn an_overdue_command_is_killed_once_by_the_supervisor_that_resumes_it(#[case] killing: Arc<Failpoint>) -> Outcome<()> {
    let run = Supervised::new(json!({})).await?;
    run.engine.launch(&run.id).await?;
    assert_matches!(run.engine.remove_stopped(&run.id).await, Err(refusal) if refusal.status() == Some(409), "a running command");
    let (worker, _wire) = behind(&run.engine, &killing, on("/kill"))?;
    for _ in 0..2 {
        let ended = timeout(ENDING, worker.supervise(&run.id, Some(Duration::ZERO), OUTPUT, unasked)).await??;
        assert_matches!(ended, supervision::Outcome::Exited { exit: Exit { status: 137, cause: None }, timed_out: true, .. });
    }
    assert_eq!(killing.calls(), 1);
    Ok(())
}

#[rstest]
#[case::after_its_deadline(Some(ENDING))]
#[case::without_a_deadline(None)]
#[tokio::test]
async fn an_exit_stays_as_recorded_though_docker_tells_it_late_and_its_logs_never(#[case] limit: Option<Duration>) -> Outcome<()> {
    let (run, waiting, reading) = (Supervised::new(json!({})).await?, Pause::before(0), Pause::before(0));
    run.engine.launch(&run.id).await?;
    let (worker, _wire) = behind(&run.engine, &waiting.point, on("/wait"))?;
    let mut first = pin!(worker.supervise(&run.id, limit, OUTPUT, unasked));
    let _untold = timeout(ENDING, waiting.during(&mut first)).await??;
    run.engine.kill(&run.id).await?;
    let recorded = run.engine.wait_exit(&run.id, None).await?;
    elapse(ENDING).await;
    let first = timeout(ENDING, first).await??;

    let (worker, _wire) = behind(&run.engine, &reading.point, on("/logs"))?;
    let mut later = pin!(worker.supervise(&run.id, limit, OUTPUT, unasked));
    let _unread = timeout(ENDING, reading.during(&mut later)).await??;
    elapse(Limits { .. }.within).await;
    let later = timeout(ENDING, later).await??;
    assert_matches!(
        (&first, &later),
        (supervision::Outcome::Exited { exit, at, timed_out: false, .. }, supervision::Outcome::Exited { exit: again, at: same, timed_out: false, output: Err(DockerError::TimedOut { .. }) })
            if [exit, again] == [&recorded; 2] && at == same,
        "{recorded:?}"
    );
    Ok(())
}

// --- [STARTS]

#[rstest]
#[case::in_the_wait_for_its_exit("/wait")]
#[case::in_its_start("/start")]
#[tokio::test]
async fn a_request_lost_before_docker_starts_a_command_is_an_error_at_once_and_leaves_the_container(#[case] request: &'static str) -> Outcome<()> {
    let run = Supervised::new(json!({})).await?;
    let (worker, _wire) = behind(&run.engine, &Fault::LostRequest.at(0), on(request))?;
    let supervised = timeout(ENDING, worker.supervise(&run.id, Some(2 * ENDING), OUTPUT, start)).await?;
    assert_matches!(supervised, Err(lost) if lost.is_disconnected());
    assert_eq!(run.engine.container(&run.id).await?.map(|held| held.started), Some(None));
    Ok(())
}

#[rstest]
#[case::and_nobody_had_started_it(false)]
#[case::and_another_program_had_started_it(true)]
#[tokio::test]
async fn a_command_somebody_removes_before_its_dispatch_never_ran_unless_docker_tells_of_a_start(#[case] is_started: bool) -> Outcome<()> {
    let (run, waiting) = (Supervised::new(json!({})).await?, Pause::before(0));
    let (worker, _wire) = behind(&run.engine, &waiting.point, on("/wait"))?;
    let mut supervision = pin!(worker.supervise(&run.id, None, OUTPUT, unasked));
    let unsubscribed = timeout(ENDING, waiting.during(&mut supervision)).await??;
    if is_started {
        run.engine.launch(&run.id).await?;
    }
    run.engine.remove(&run.id).await?;
    unsubscribed.resume();
    let outcome = timeout(ENDING, supervision).await??;
    assert_matches!((outcome, is_started), (supervision::Outcome::Retired, false) | (supervision::Outcome::Missing, true));
    Ok(())
}

#[tokio::test]
async fn a_command_that_succeeded_and_is_gone_before_the_decision_to_retire_it_keeps_its_exit() -> Outcome<()> {
    let run = Supervised::new(json!({ "Entrypoint": ["true"], "HostConfig": { "AutoRemove": true } })).await?;
    let retire = async || {
        run.engine.launch(&run.id).await?;
        removed(&run.engine, &run.id).await.map_err(|error| io::Error::other(error.to_string()))?;
        Ok::<_, DockerError>(Dispatch::Retire)
    };
    assert_matches!(run.supervised(None, OUTPUT, retire).await?, supervision::Outcome::Exited { exit: Exit { status: 0, cause: None }, timed_out: false, .. });
    Ok(())
}

#[tokio::test]
async fn a_refused_start_keeps_its_reason_until_the_command_is_started_again() -> Outcome<()> {
    let run = Supervised::new(json!({ "Entrypoint": [format!("/{}", Uuid::new_v4())] })).await?;
    let first = run.supervised(None, OUTPUT, start).await?;
    let recovered = run.supervised(None, OUTPUT, async || Ok(Dispatch::Retire)).await?;
    let repeated = run.supervised(None, OUTPUT, start).await?;
    let reasons = [first, recovered, repeated].map(|outcome| if let supervision::Outcome::Refused { reason } = outcome { Ok(reason) } else { Err(Box::new(outcome)) });
    assert_matches!(&reasons, [Ok(first), Ok(recovered), Ok(repeated)] if !first.is_empty() && [recovered, repeated] == [first; 2]);
    Ok(())
}
