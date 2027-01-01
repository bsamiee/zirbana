use core::{assert_matches, pin::pin, time::Duration};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use futures::FutureExt;
use itertools::Itertools;
use rstest::rstest;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, copy, sink};
use tokio::net::unix::pipe::{OpenOptions, Sender};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::{sleep, timeout};
use zirbana::reference::LOCAL;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, app, backend, environment, machine, node, postgres, ssh};
use zirbana_deployment::inspection::Inspection;
use zirbana_deployment::releases::runs::{Action, RunReport, RunState};
use zirbana_deployment::requests::releases::{Apply, FollowRun};
use zirbana_deployment::requests::{Operation, OperationResult};
use zirbana_deployment::{FailureClass, RunHandle, SuggestedCall, SuggestedRun};

use super::{Invocation, ProcessFifo, Project, Variant, WITHIN, failure, hurried, input, module};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn asked(docker: &UnixListener) -> io::Result<UnixStream> {
    loop {
        let (mut asking, _) = docker.accept().await?;
        match asking.read_u8().await {
            Err(left) if left.kind() == ErrorKind::UnexpectedEof => (),
            asked => break asked.map(|_| asking),
        }
    }
}

async fn hung_up(mut asking: UnixStream) -> Outcome { Ok(timeout(WITHIN, copy(&mut asking, &mut sink())).await?.map(drop)?) }

async fn report(project: &Project, action: Action, run: &RunHandle) -> Outcome<RunReport> { project.engine(&["run", &action.to_string(), &run.id.to_string()]).answer().await }

async fn opened(file: &Path) -> io::Result<Sender> {
    loop {
        match OpenOptions::new().open_sender(file) {
            Err(unread) if Errno::from_io_error(&unread) == Some(Errno::NXIO) => sleep(Duration::from_millis(5)).await,
            opened => return opened,
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn declared() -> Backend {
    let production = environment("production").machines(machine("web", ssh("127.0.0.1").port(1)));
    backend("tools").apps(app("web", node("./web")).resources("db", postgres())).environments(production)
}

async fn detached_run(project: &Project, docker: &UnixListener) -> Outcome<(RunHandle, UnixStream)> {
    let mut applying = project.engine(&["apply", "--json"]).start()?;
    let asking = applying.until(asked(docker)).await??;
    applying.signal(Signal::INT)?;
    let (status, Variant { value: run }) = applying.answered::<Variant<RunHandle>>().await?;
    assert_eq!((status, run.environment.as_ref()), (ExitCode::TempFail, LOCAL), "{run}");
    Ok((run, asking))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STARTUP]

#[rstest]
#[case::up(&["up"], Signal::INT)]
#[case::plan(&["plan"], Signal::TERM)]
#[case::exec(&["exec", "app:web", "--", "true"], Signal::INT)]
#[case::connect(&["connect", "app:web/database:db"], Signal::TERM)]
#[case::logs(&["logs", "app:web"], Signal::INT)]
#[case::metrics(&["metrics"], Signal::TERM)]
#[case::prune(&["prune"], Signal::INT)]
#[case::rebind(&["rebind", "former"], Signal::TERM)]
#[tokio::test]
async fn a_signal_ends_a_command_that_waits_on_docker_as_a_temporary_failure(#[case] command: &[&str], #[case] signal: Signal) -> Outcome {
    let project = Project::declaring(&declared())?;
    let docker = UnixListener::bind(project.docker())?;
    let mut waiting = project.engine(command).start()?;
    let asking = waiting.until(asked(&docker)).await??;
    waiting.signal(signal)?;
    waiting.unanswered(ExitCode::TempFail).await?;
    hung_up(asking).await
}

#[rstest]
#[tokio::test]
async fn a_command_past_its_time_stops_waiting_on_docker(#[values("plan", "up")] command: &str) -> Outcome {
    let project = Project::declaring(&declared())?;
    let docker = UnixListener::bind(project.docker())?;
    let (_, waiting, asking) = hurried(&mut project.engine(&[command]), || asked(&docker)).await?;
    waiting.unanswered(ExitCode::TempFail).await?;
    hung_up(asking).await
}

#[rstest]
#[case::the_state_of_the_checkout(&["exec", "app:web", "--", "touch", "started"], |project: &Project| project.state_folder(LOCAL).map(|state| state.join("tools/local/head")))]
#[case::the_state_it_claims(&["state", "adopt", "production", "machine:web"], |project: &Project| project.state_folder("production").map(|state| state.join("tools/production/head")))]
#[case::the_list_of_its_readers(&["state", "share", "readers"], |project: &Project| Ok(project.path("readers")))]
#[tokio::test]
async fn a_command_past_its_time_stops_waiting_for_a_file(#[case] command: &[&str], #[case] file: fn(&Project) -> io::Result<PathBuf>) -> Outcome {
    let project = Project::declaring(&declared())?;
    let file = file(&project)?;
    fs_err::create_dir_all(file.with_file_name(""))?;
    mkfifoat(CWD, &file, Mode::RWXU)?;
    let (_, waiting, _unwritten) = hurried(project.engine(command).env("ZIRBANA_MACHINE_WEB_KEY", "trial"), || opened(&file)).await?;
    let refusal = waiting.unanswered(ExitCode::TempFail).await?;
    assert!(!fs_err::exists(project.path("web/started"))?, "{refusal}");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_apply_returns_the_run_to_cancel_and_follow() -> Outcome {
    let project = Project::declaring(&declared())?;
    let docker = UnixListener::bind(project.docker())?;
    let (run, asking) = detached_run(&project, &docker).await?;
    let mut working = pin!(hung_up(asking));
    assert_matches!(working.as_mut().now_or_never(), None, "worker of {run} after the interruption");

    let cancelled = report(&project, Action::Cancel, &run).await?;
    assert_matches!(cancelled.status, RunState::Cancelling | RunState::Cancelled { .. }, "{cancelled:?}");
    let ended = report(&project, Action::Follow, &run).await?;
    working.await?;
    assert_eq!([&cancelled, &ended].map(|report| (report.run.id, &report.run.environment)), [(run.id, &run.environment); 2]);
    assert_matches!((&ended.status, ended.end), (RunState::Cancelled { failure }, Some(end)) if failure.cancelled && end == ended.cursor, "{ended:?}");
    Ok(())
}

#[rstest]
#[case::at_work(&[], SuggestedCall::RunResume)]
#[case::asked_to_stop(&[Action::Cancel], SuggestedCall::RunCancel)]
#[tokio::test]
async fn whoever_follows_a_run_whose_worker_was_killed_learns_which_call_goes_on(#[case] requests: &[Action], #[case] next: fn(SuggestedRun) -> SuggestedCall) -> Outcome {
    let project = Project::declaring(&declared())?;
    let docker = UnixListener::bind(project.docker())?;
    let (run, asking) = detached_run(&project, &docker).await?;
    let worker = asking.peer_cred()?.pid().and_then(Pid::from_raw).ok_or("the worker is no process")?;
    kill_process(worker, Signal::STOP)?;
    for request in requests {
        let requested = report(&project, *request, &run).await?;
        assert_matches!(requested.status, RunState::Cancelling, "{requested:?}");
    }
    kill_process(worker, Signal::KILL)?;
    let followed = failure(project.invoke::<RunReport>(FollowRun::ID, &json!({ "id": run.id })).await?)?;
    let expected = next(run.clone().into()).in_directory(Some(&fs_err::canonicalize(&project.folder)?));
    assert_eq!((followed.class, followed.run.map(|run| run.id), followed.next.as_deref()), (FailureClass::Retry, Some(run.id), Some(&expected)), "{}", followed.message);
    Ok(())
}

#[tokio::test]
async fn a_definition_ends_with_the_command_that_evaluates_it() -> Outcome {
    let source = format!(r#"import {{ spawnSync }} from "node:child_process"; spawnSync("sh", ["-c", "{}"]); export default {{ schema: "<version>", backend: "tools" }};"#, ProcessFifo::HOLDING);
    let project = Project::new(&[("backend.ts", &source)])?;
    let (scratch, fifo) = (TempDir::new()?, ProcessFifo::new(project.folder.path())?);
    let mut evaluating = project.engine(&["config"]).env("TMPDIR", scratch.path()).start()?;
    let evaluation = evaluating.until(fifo.started()).await??;
    evaluating.signal(Signal::INT)?;
    let refusal = evaluating.unanswered(ExitCode::TempFail).await?;
    evaluation.ended().await?;
    assert_matches!(fs_err::read_dir(scratch.path())?.next().transpose()?, None, "{refusal}");
    Ok(())
}

// --- [CLAIMS]

#[tokio::test]
async fn whoever_meets_a_claim_is_led_to_its_holder_and_can_end_it() -> Outcome {
    let project = Project::new(&[("backend.ts", "throw new Error('the definition of the folder');")])?;
    let (folder, file) = ("-team's checkout", "team's definition.json");
    let compiled = backend("tools").environments(environment("production")).document()?.to_string();
    fs_err::os::unix::fs::symlink(project.folder.path(), project.home.path().join(folder))?;
    fs_err::write(project.home.path().join(file), &compiled)?;
    let (directory, chosen) = (format!("--directory={folder}"), format!("--definition={file}"));
    let at_home = |arguments: &[&str]| {
        let mut command = project.at_home(arguments);
        command.env("ZIRBANA_TIMEOUT", "3s").env("ZIRBANA_MACHINE_WEB_KEY", "trial");
        command
    };
    let run = |arguments: &[&str]| at_home(&[&[directory.as_str(), &chosen], arguments].concat());
    let next = |told: &str| told.lines().find_map(|line| line.strip_prefix("next: zirbana ")).and_then(shlex::split);
    let _claim = project.claim("production").await?;

    let told = run(&["apply", "production"]).refused(ExitCode::TempFail).await?;
    let advice = next(&told).ok_or_else(|| format!("no advice in {told}"))?;
    let inspection = at_home(&advice.iter().map(String::as_str).collect_vec()).answer::<Inspection>().await?;
    assert_matches!(inspection.holders.as_slice(), [holder] if holder.user == "ann", "{told}");
    for (text, claiming) in [(compiled, &["apply", "production"][..]), (declared().document()?.to_string(), &["state", "adopt", "production", "machine:web"][..])] {
        let told = at_home(&[&[directory.as_str(), "--definition", "-"], claiming].concat()).stdin(input(&text)?).refused(ExitCode::TempFail).await?;
        assert_eq!(next(&told), None, "no advice can read the same input again: {told}");
    }

    run(&["state", "unlock", "production"]).text().await?;
    run(&["apply", "production"]).report().await?.whole()
}

#[tokio::test]
async fn a_program_can_make_the_next_call_of_a_failure_as_it_stands() -> Outcome {
    let project = Project::new(&[("team/site/backend.ts", &module(&backend("tools").environments(environment("production")))?)])?;
    let _claim = project.claim("production").await?;
    let asked = |name: &str, arguments: &Value| {
        let mut command = project.engine(&["internal", "operation", name]);
        command.envs([("ZIRBANA_DIR", "team"), ("ZIRBANA_TIMEOUT", "5s")]).stdin(input(&arguments.to_string())?).start()
    };
    let refused = failure::<Value>(asked(Apply::ID, &json!({ "environment": "production", "in": { "directory": "site" } }))?.answer().await?)?;
    let next = json!(refused.next);
    let inspection = asked(next["name"].as_str().unwrap_or_default(), &next["arguments"])?.answer::<OperationResult<Inspection>>().await?.into_result()?;
    assert_eq!(inspection.holders.len(), 1, "{next}");
    Ok(())
}

#[tokio::test]
async fn the_claim_of_a_checkout_is_shown_and_ended_by_the_name_local() -> Outcome {
    let project = Project::declaring(&backend("tools"))?;
    let holders = async || project.engine(&["state", "inspect", LOCAL]).answer::<Inspection>().await.map(|inspection| inspection.holders.len());
    let _claim = project.claim(LOCAL).await?;
    assert_eq!(holders().await?, 1);
    project.engine(&["state", "unlock", LOCAL]).text().await?;
    assert_eq!(holders().await?, 0);
    Ok(())
}
