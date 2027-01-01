use core::{assert_matches, num::NonZero, pin::pin, time::Duration};
use std::{io, sync::Arc};

use bollard::models::{HostConfig, RestartPolicyNameEnum};
use rstest::rstest;
use serde_json::value;
use tempfile::TempDir;
use tokio::time::{self, timeout};
use uuid::Uuid;
use zirbana_docker::containers::events::Action;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::runs::{Run, Stage};
use zirbana_docker::containers::supervision::{self, Dispatch};
use zirbana_docker::containers::{Exit, ExitCause, Revision};
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_docker_tests::{Call, events_during};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_machine::{Machine, Privilege};
use zirbana_registry::sha256;

use super::{ENDING, Outcome, Shop, archive, on, restarting, words};

// --- [VALUES] --------------------------------------------------------------------------

const OUTPUT: NonZero<usize> = NonZero::new(1024).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

struct Supervised {
    shop: Shop,
    id: String,
}

impl Supervised {
    async fn new(entrypoint: Option<Vec<String>>, removes_itself: bool) -> Outcome<Self> {
        let shop = Shop::open("supervision")?;
        let mut run = on(shop.echoing("run"), HostConfig { auto_remove: Some(removes_itself), ..HostConfig::default() });
        run.body.entrypoint = entrypoint.or(run.body.entrypoint.take());
        let id = shop.create(&run).await?;
        Ok(Self { shop, id })
    }

    async fn supervised(&self, before_start: impl AsyncFnOnce() -> Result<Dispatch, DockerError>) -> Outcome<supervision::Outcome<Result<String, DockerError>>> {
        Ok(timeout(ENDING, self.shop.supervise(&self.id, None, OUTPUT, before_start)).await??)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_attachment(call: &Call) -> bool { matches!(call, Call::Other { path, .. } if path.ends_with("/attach")) }

async fn elapse(duration: Duration) {
    time::pause();
    time::advance(duration + Duration::from_millis(1)).await;
    time::resume();
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn start() -> Result<Dispatch, DockerError> { Ok(Dispatch::Start) }
async fn unasked() -> Result<Dispatch, DockerError> { Err(io::Error::from(io::ErrorKind::AlreadyExists).into()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RUNS]

#[rstest]
#[case::before_docker_was_asked(Fault::CrashBefore, false)]
#[case::after_docker_started_it(Fault::CrashAfter, true)]
#[tokio::test]
async fn a_stored_command_runs_at_most_once_and_the_next_supervisor_records_how_it_ended(#[case] fault: Fault, #[case] is_started: bool) -> Outcome<()> {
    let (shop, home) = (Shop::open("resumed")?, TempDir::new_in("/tmp")?);
    let (machine, privilege) = (&Machine::LOCAL, Privilege::User);
    let [key, token] = [(); 2].map(|()| Uuid::new_v4().to_string());
    let program = b"cat /etc/key; printf %s \"$TOKEN\"; exit 37";
    let revision = Revision::new(home.path(), sha256(program));
    fs_err::write(&revision.archive, archive(&[("app/main", Some(program))])?)?;
    let uploads = vec![Upload { path: "/etc/key".to_owned(), bytes: key.clone().into_bytes().into(), .. }];
    let web = on(shop.echoing("web"), HostConfig { restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED)), ..HostConfig::default() });
    let mut declared = ContainerSpec { uploads, revision: Some(revision), ..web };
    declared.body.entrypoint = Some(words(["sh", "/app/main"]));
    declared.body.env = Some(vec![format!("TOKEN={token}")]);
    let stored = ContainerSpec::deserialize(ContainerSpec::serialize(&declared, value::Serializer)?)?;
    let container = shop.create(&stored.invocation(&shop.project, shop.project.container_name("run"), [])).await?;

    let (run, point) = (Run { folder: home.path().join("run"), container }, fault.at(0));
    let withdrawn = Run { folder: home.path().join("withdrawn"), ..run.clone() };
    withdrawn.prepare(machine, privilege, Dispatch::Start).await?;
    let decided = [withdrawn.withdraw(machine, privilege).await?, withdrawn.prepare(machine, privilege, Dispatch::Start).await?];
    assert_eq!(decided, [Stage::Withdrawn, Stage::Withdrawn], "a repeated request changes no decision");
    timeout(ENDING, withdrawn.supervise(&shop, None, OUTPUT)).await??;
    assert_eq!(shop.container(&run.container).await?.map(|held| held.started), Some(None), "a withdrawn run never starts");

    let first = shop.cut(&point, Call::is_start)?;
    assert_eq!(run.prepare(machine, privilege, Dispatch::Start).await?, Stage::Ready, "{point}");
    assert_matches!(timeout(ENDING, first.run(run.supervise(&first, None, OUTPUT))).await??, None, "{point}");
    assert_eq!(run.withdraw(machine, privilege).await?, Stage::Started, "a recorded start cannot be withdrawn, {point}");

    timeout(ENDING, run.supervise(&shop, None, OUTPUT)).await??;
    let stage = run.stage(machine, privilege).await?;
    shop.remove_stopped(&run.container).await?;
    let printed = match &stage {
        Stage::Ended(supervision::Outcome::Retired) => None,
        Stage::Ended(supervision::Outcome::Exited { exit: Exit { status: 37, cause: None }, output: Ok(output), .. }) => Some(output.clone()),
        other => return Err(format!("{other:?} after {point}").into()),
    };
    assert_eq!(printed, is_started.then(|| format!("{key}{token}")), "{point}");
    run.supervise(&shop, None, OUTPUT).await?;
    assert_eq!(run.stage(machine, privilege).await?, stage, "a later supervisor leaves the outcome, {point}");
    run.remove(machine, privilege).await?;
    assert_eq!(run.stage(machine, privilege).await?, Stage::Absent, "{point}");
    Ok(())
}

#[rstest]
#[case::of_a_failure(3, Some(ExitCause::OutOfMemory))]
#[case::of_no_success(0, None)]
#[tokio::test]
async fn a_process_that_ran_out_of_memory_is_the_cause(#[case] status: u32, #[case] cause: Option<ExitCause>) -> Outcome<()> {
    let (shop, memory) = (Shop::open("memory")?, Some(32 << 20));
    let script = format!("dd if=/dev/zero of=/dev/null bs=64M count=1; sleep 2; exit {status}");
    let id = shop.create(&shop.program("run", &script, HostConfig { memory, memory_swap: memory, ..HostConfig::default() })).await?;
    let (ended, events) = events_during(&shop, timeout(ENDING, shop.supervise(&id, None, OUTPUT, start))).await?;
    let supervised = match ended?? {
        supervision::Outcome::Exited { exit, .. } => exit,
        other => return Err(format!("{other:?}").into()),
    };
    let told = events.into_iter().find_map(|event| if let Action::Exited { exit, .. } = event.action { Some(exit) } else { None });
    let held = shop.container(&id).await?.and_then(|held| held.exit().cloned());
    assert_eq!([Some(supervised), told, held], [(); 3].map(|()| Some(Exit { status, cause: cause.clone() })), "supervised, told in an event and held by the container");
    Ok(())
}

// --- [OUTPUT]

#[tokio::test]
async fn automatic_removal_preserves_the_output_of_both_streams() -> Outcome<()> {
    let run = Supervised::new(Some(words(["sh", "-c", "printf 'out \\t\\n\\n'; printf 'err\\t \\n\\n' >&2; exit 37"])), true).await?;
    let ended = run.supervised(start).await?;
    run.shop.removed(&run.id).await?;
    let printed = ["out \t\n\nerr\t \n\n", "err\t \n\nout \t\n\n"];
    assert_matches!(ended, supervision::Outcome::Exited { exit: Exit { status: 37, cause: None }, output: Ok(output), .. } if printed.contains(&output.as_str()));
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::to_a_start_it_never_got(Some(Pause::before(0).point), None, None)]
#[case::to_its_start(Some(Pause::after(0).point), None, Some(137))]
#[case::to_its_inspection(None, Some(Pause::before(1).point), Some(137))]
#[case::to_both_and_lost_them(Some(Fault::LostReply.at(0)), Some(Fault::LostReply.at(1)), Some(137))]
#[tokio::test]
async fn a_command_ends_at_its_deadline_while_docker_owes_a_reply(#[case] starting: Option<Arc<Failpoint>>, #[case] inspecting: Option<Arc<Failpoint>>, #[case] killed: Option<u32>) -> Outcome<()> {
    let run = Supervised::new(None, true).await?;
    let [starts, inspections] = [&starting, &inspecting].map(|point| point.clone().unwrap_or_else(Failpoint::off));
    let starter = run.shop.cut(&starts, Call::is_start)?;
    let worker = starter.cut(&inspections, |call| matches!(call, Call::Read { path } if path.ends_with("/json")))?;
    let mut supervision = pin!(worker.supervise(&run.id, Some(ENDING), OUTPUT, start));
    let unanswered = async {
        for point in [&starting, &inspecting].into_iter().flatten() {
            point.reached().await;
        }
        run.shop.container(&run.id).await
    };
    tokio::select! {
        biased;
        ended = &mut supervision => return Err(format!("the supervision ended before the deadline: {ended:?}").into()),
        held = timeout(ENDING, unanswered) => assert_eq!(held??.map(|held| held.is_running()), Some(killed.is_some())),
    }
    elapse(ENDING).await;
    let ended = match timeout(ENDING, supervision).await?? {
        supervision::Outcome::Exited { exit: Exit { status, cause: Some(ExitCause::TimeLimit) }, .. } => Some(status),
        supervision::Outcome::Retired => None,
        other => return Err(format!("{other:?} at the deadline").into()),
    };
    run.shop.removed(&run.id).await?;
    assert_eq!(ended, killed, "the end of a container that no later start can find");
    assert_eq!(starts.calls(), 1, "the start is sent once");
    Ok(())
}

#[rstest]
#[case::and_answers(Failpoint::off())]
#[case::and_its_answer_is_lost(Fault::LostReply.at(0))]
#[tokio::test]
async fn an_overdue_command_is_killed_once_by_the_supervisor_that_resumes_it(#[case] killing: Arc<Failpoint>) -> Outcome<()> {
    let run = Supervised::new(None, false).await?;
    run.shop.launch(&run.id).await?;
    assert_matches!(run.shop.remove_stopped(&run.id).await, Err(refusal) if refusal.status() == Some(409), "a running command");
    let worker = run.shop.cut(&killing, Call::is_kill)?;
    for _ in 0..2 {
        let ended = timeout(ENDING, worker.supervise(&run.id, Some(Duration::ZERO), OUTPUT, unasked)).await??;
        assert_matches!(ended, supervision::Outcome::Exited { exit: Exit { status: 137, cause: Some(ExitCause::TimeLimit) }, .. });
    }
    assert_eq!(killing.calls(), 1);
    Ok(())
}

#[rstest]
#[case::after_its_deadline(Some(ENDING))]
#[case::without_a_deadline(None)]
#[tokio::test]
async fn an_exit_stays_as_recorded_though_docker_tells_it_late_and_its_logs_never(#[case] limit: Option<Duration>) -> Outcome<()> {
    let (run, waiting, reading) = (Supervised::new(None, false).await?, Pause::before(0), Pause::before(0));
    run.shop.launch(&run.id).await?;
    let worker = run.shop.cut(&waiting.point, Call::is_wait)?;
    let mut first = pin!(worker.supervise(&run.id, limit, OUTPUT, unasked));
    let _untold = timeout(ENDING, waiting.during(&mut first)).await??;
    run.shop.kill(&run.id).await?;
    let recorded = run.shop.wait_exit(&run.id, None).await?;
    elapse(ENDING).await;
    let first = timeout(ENDING, first).await??;

    let worker = run.shop.cut(&reading.point, |call| matches!(call, Call::Read { path } if path.ends_with("/logs")))?;
    let mut later = pin!(worker.supervise(&run.id, limit, OUTPUT, unasked));
    let _unread = timeout(ENDING, reading.during(&mut later)).await??;
    elapse(Duration::from_mins(2)).await;
    let later = timeout(ENDING, later).await??;
    assert_matches!(
        (&first, &later),
        (supervision::Outcome::Exited { exit, at, .. }, supervision::Outcome::Exited { exit: again, at: same, output: Err(DockerError::TimedOut { .. }) })
            if [exit, again] == [&recorded; 2] && at == same,
        "{recorded:?}"
    );
    Ok(())
}

// --- [STARTS]

#[rstest]
#[case::to_read_its_output(is_attachment)]
#[case::to_start_it(Call::is_start)]
#[tokio::test]
async fn a_request_lost_before_docker_starts_a_command_is_an_error_at_once_and_leaves_the_container(#[case] is_lost: fn(&Call) -> bool) -> Outcome<()> {
    let run = Supervised::new(None, false).await?;
    let worker = run.shop.cut(&Fault::LostRequest.at(0), is_lost)?;
    let supervised = timeout(ENDING, worker.supervise(&run.id, Some(2 * ENDING), OUTPUT, start)).await?;
    assert_matches!(supervised, Err(lost) if lost.is_disconnected());
    assert_eq!(run.shop.container(&run.id).await?.map(|held| held.started), Some(None));
    Ok(())
}

#[rstest]
#[case::and_nobody_had_started_it(false)]
#[case::and_another_program_had_started_it(true)]
#[tokio::test]
async fn a_command_somebody_removes_before_its_dispatch_never_ran_unless_docker_tells_of_its_end(#[case] is_started: bool) -> Outcome<()> {
    let (run, waiting) = (Supervised::new(None, false).await?, Pause::before(0));
    let worker = run.shop.cut(&waiting.point, is_attachment)?;
    let mut supervision = pin!(worker.supervise(&run.id, None, OUTPUT, unasked));
    let unattached = timeout(ENDING, waiting.during(&mut supervision)).await??;
    if is_started {
        run.shop.launch(&run.id).await?;
    }
    run.shop.remove(&run.id).await?;
    unattached.resume();
    let outcome = timeout(ENDING, supervision).await??;
    assert_matches!((outcome, is_started), (supervision::Outcome::Retired, false) | (supervision::Outcome::Exited { exit: Exit { status: 137, cause: None }, output: Err(_), .. }, true));
    Ok(())
}

#[tokio::test]
async fn a_command_that_succeeded_and_is_gone_before_the_decision_to_retire_it_keeps_its_exit() -> Outcome<()> {
    let run = Supervised::new(Some(words(["true"])), true).await?;
    let retire = async || {
        run.shop.launch(&run.id).await?;
        run.shop.removed(&run.id).await.map_err(|error| io::Error::other(error.to_string()))?;
        Ok::<_, DockerError>(Dispatch::Retire)
    };
    assert_matches!(run.supervised(retire).await?, supervision::Outcome::Exited { exit, .. } if exit.is_success());
    Ok(())
}

#[tokio::test]
async fn a_refused_start_is_told_with_its_reason_though_the_container_removed_itself() -> Outcome<()> {
    let run = Supervised::new(Some(vec![format!("/{}", Uuid::new_v4())]), true).await?;
    assert_matches!(run.supervised(start).await?, supervision::Outcome::Refused(reason) if !reason.is_empty());
    run.shop.removed(&run.id).await
}

#[tokio::test]
async fn a_refused_start_keeps_its_reason_until_the_command_is_started_again() -> Outcome<()> {
    let run = Supervised::new(Some(vec![format!("/{}", Uuid::new_v4())]), false).await?;
    let first = run.supervised(start).await?;
    let recovered = run.supervised(async || Ok(Dispatch::Retire)).await?;
    let repeated = run.supervised(start).await?;
    let reasons = [first, recovered, repeated].map(|outcome| if let supervision::Outcome::Refused(reason) = outcome { Ok(reason) } else { Err(Box::new(outcome)) });
    assert_matches!(&reasons, [Ok(first), Ok(recovered), Ok(repeated)] if !first.is_empty() && [recovered, repeated] == [first; 2]);
    Ok(())
}
