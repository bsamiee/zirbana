use core::{assert_matches, error::Error, iter, pin::pin, time::Duration};
use std::path::{Path, PathBuf};
use std::{io, process::Stdio};

use futures::FutureExt;
use rstest::rstest;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, copy, sink};
use tokio::net::unix::pipe::{OpenOptions, Sender};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana::reference::LOCAL;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::releases::Apply;
use zirbana_deployment::requests::runs::{Action, RunRequest};
use zirbana_deployment::requests::{Declaration, OperationResult};
use zirbana_deployment::{FailureClass, RunHandle, SuggestedCall, SuggestedRun};
use zirbana_state::Holder;

use super::{CommandOutput, ProcessFifo, Project, Submission, WITHIN, document, given_time, input};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Inspection {
    holders: Vec<Holder>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn definition() -> Value {
    json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "resources": { "db": { "postgres": {} } } }],
        "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }] }]
    })
}

async fn asked(docker: &UnixListener) -> io::Result<UnixStream> {
    let (mut asking, _) = docker.accept().await?;
    asking.read_u8().await?;
    Ok(asking)
}

async fn opened(file: &Path) -> io::Result<Sender> {
    loop {
        match OpenOptions::new().open_sender(file) {
            Err(unread) if Errno::from_io_error(&unread) == Some(Errno::NXIO) => sleep(Duration::from_millis(5)).await,
            opened => return opened,
        }
    }
}

async fn stopped<Peer>(mut command: Command, signal: Signal, ready: impl Future<Output = io::Result<Peer>>) -> io::Result<(CommandOutput, Peer)> {
    let engine = command.kill_on_drop(true).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = engine.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(io::ErrorKind::NotFound)?;
    let stopping = async {
        let mut ended = pin!(engine.wait_with_output());
        let peer = tokio::select! {
            biased;
            output = &mut ended => Err(io::Error::other(format!("ended before the request: {:?}", CommandOutput::from(output?)))),
            peer = ready => peer,
        }?;
        kill_process(pid, signal)?;
        Ok((CommandOutput::from(ended.await?), peer))
    };
    timeout(WITHIN, stopping).await?
}

async fn expired<Peer>(project: &Project, arguments: &[&str], ready: impl AsyncFn() -> io::Result<Peer>) -> io::Result<(CommandOutput, Peer)> {
    let expiring = async |limit: Duration| {
        let mut command = Command::from(project.engine_within(limit, arguments));
        command.env("ZIRBANA_MACHINE_WEB_KEY", "trial").kill_on_drop(true);
        let mut ended = pin!(command.output());
        let peer = tokio::select! {
            biased;
            peer = ready() => Some(peer?),
            _ = &mut ended => None,
        };
        match peer {
            Some(peer) => Ok(Some((CommandOutput::from(ended.await?), peer))),
            None => Ok(None),
        }
    };
    given_time(expiring).await
}

async fn hung_up((answer, mut asking): (CommandOutput, UnixStream)) -> io::Result<()> {
    timeout(WITHIN, copy(&mut asking, &mut sink())).await??;
    assert_matches!((&answer.status, answer.stdout.as_bytes()), (Ok(ExitCode::TempFail), []), "{answer:?}");
    Ok(())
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
async fn a_signal_ends_a_command_that_waits_on_docker_as_a_temporary_failure(#[case] command: &[&str], #[case] signal: Signal) -> io::Result<()> {
    let project = Project::declaring(&definition())?;
    let docker = UnixListener::bind(project.docker())?;
    hung_up(stopped(Command::from(project.engine(command)), signal, asked(&docker)).await?).await
}

#[rstest]
#[tokio::test]
async fn a_command_past_its_time_stops_waiting_on_docker(#[values("plan", "up")] command: &str) -> io::Result<()> {
    let project = Project::declaring(&definition())?;
    let docker = UnixListener::bind(project.docker())?;
    hung_up(expired(&project, &[command], async || asked(&docker).await).await?).await
}

#[rstest]
#[case::the_state_of_the_checkout(&["exec", "app:web", "--", "touch", "started"], |project: &Project| project.state_folder(LOCAL).map(|state| state.join("tools/local/head")))]
#[case::the_state_it_claims(&["state", "adopt", "production", "machine:web"], |project: &Project| project.state_folder("production").map(|state| state.join("tools/production/head")))]
#[case::the_list_of_its_readers(&["state", "share", "readers"], |project: &Project| Ok(project.path("readers")))]
#[tokio::test]
async fn a_command_past_its_time_stops_waiting_for_a_file(#[case] command: &[&str], #[case] file: fn(&Project) -> io::Result<PathBuf>) -> io::Result<()> {
    let project = Project::declaring(&definition())?;
    let file = file(&project)?;
    fs_err::create_dir_all(file.with_file_name(""))?;
    mkfifoat(CWD, &file, Mode::RWXU)?;
    let (answer, _unwritten) = expired(&project, command, async || opened(&file).await).await?;
    assert_matches!((&answer.status, answer.stdout.as_bytes(), fs_err::exists(project.path("web/started"))?), (Ok(ExitCode::TempFail), [], false), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_apply_returns_the_run_to_cancel_and_follow() -> io::Result<()> {
    let project = Project::declaring(&definition())?;
    let docker = UnixListener::bind(project.docker())?;
    let (answer, mut asking) = stopped(Command::from(project.engine(&["apply", "--json"])), Signal::INT, asked(&docker)).await?;
    let Submission::Receipt(RunHandle { id: run, environment }) = answer.report(ExitCode::TempFail)?;
    let mut discard = sink();
    let mut disconnected = pin!(copy(&mut asking, &mut discard));
    let early = disconnected.as_mut().now_or_never();
    let id = run.to_string();
    let report = async |action: Action| {
        let command = project.engine(&["run", &action.to_string(), &id, "--json"]);
        let output = timeout(WITHIN, Command::from(command).kill_on_drop(true).output()).await??;
        CommandOutput::from(output).report::<RunReport>(ExitCode::Ok)
    };
    let cancelled = report(Action::Cancel).await?;
    assert_matches!(early, None, "worker of run {run} after the interruption");
    assert_eq!((cancelled.run.id, &cancelled.run.environment, environment.as_ref()), (run, &environment, LOCAL), "{cancelled:?}");
    assert_matches!(cancelled.status, RunState::Cancelling | RunState::Cancelled { .. }, "{cancelled:?}");
    let ended = report(Action::Follow).await?;
    timeout(WITHIN, disconnected).await??;
    assert_eq!((ended.run.id, ended.end), (run, Some(ended.cursor)), "{ended:?}");
    assert_matches!(&ended.status, RunState::Cancelled { failure: Some(failure) } if failure.cancelled, "{ended:?}");
    Ok(())
}

#[rstest]
#[case::at_work(&[], SuggestedCall::RunResume)]
#[case::asked_to_stop(&[Action::Cancel], SuggestedCall::RunCancel)]
#[tokio::test]
async fn whoever_follows_a_run_whose_worker_was_killed_learns_which_call_goes_on(#[case] requests: &[Action], #[case] next: fn(SuggestedRun) -> SuggestedCall) -> io::Result<()> {
    let project = Project::declaring(&definition())?;
    let docker = UnixListener::bind(project.docker())?;
    let (answer, asking) = stopped(Command::from(project.engine(&["apply", "--json"])), Signal::INT, asked(&docker)).await?;
    let Submission::Receipt(run) = answer.report(ExitCode::TempFail)?;
    let worker = asking.peer_cred()?.pid().and_then(Pid::from_raw).ok_or(io::ErrorKind::NotFound)?;
    kill_process(worker, Signal::STOP)?;
    for request in requests {
        let requested = CommandOutput::capture(&mut project.engine(&["run", &request.to_string(), &run.id.to_string(), "--json"]))?.report::<RunReport>(ExitCode::Ok)?;
        assert_matches!(requested.status, RunState::Cancelling, "{requested:?}");
    }
    kill_process(worker, Signal::KILL)?;
    let followed = project.invoke::<RunReport>(RunRequest::<{ Action::Follow }>::ID, &json!({ "id": run.id }))?;
    let OperationResult::Failed { failure } = followed else { return Err(io::Error::other(format!("{followed:?}"))) };
    assert_eq!((failure.class, failure.run.as_ref().map(|run| run.id)), (FailureClass::Retry, Some(run.id)), "{failure:?}");
    assert!(failure.next.as_ref().is_some_and(|call| call.to_string().starts_with(&next(run.into()).to_string())), "{failure:?}");
    Ok(())
}

#[tokio::test]
async fn a_definition_ends_with_the_command_that_evaluates_it() -> io::Result<()> {
    let source = format!(r#"import {{ spawnSync }} from "node:child_process"; spawnSync("sh", ["-c", "{}"]); export default {{ schema: "<version>", backend: "tools" }};"#, ProcessFifo::HOLDING);
    let project = Project::new(&[("backend.ts", &source)])?;
    let (scratch, fifo) = (TempDir::new()?, ProcessFifo::new(project.folder.path())?);
    let mut config = Command::from(project.engine(&["config"]));
    config.env("TMPDIR", scratch.path());
    let (answer, evaluation) = stopped(config, Signal::INT, fifo.started()).await?;
    timeout(WITHIN, evaluation.ended()).await??;
    let left = fs_err::read_dir(scratch.path())?.next().transpose()?;
    assert_matches!((&answer.status, answer.stdout.as_bytes(), left), (Ok(ExitCode::TempFail), [], None), "{answer:?}");
    Ok(())
}

// --- [CLAIMS]

#[tokio::test]
async fn whoever_meets_a_claim_is_led_to_its_holder_and_can_end_it() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[("backend.ts", "throw new Error('the definition of the folder');")])?;
    let (folder, file, compiled) = ("-team's checkout", "team's definition.json", document(&json!({ "environments": [{ "id": "environment:production" }] })));
    fs_err::os::unix::fs::symlink(project.folder.path(), project.home.path().join(folder))?;
    fs_err::write(project.home.path().join(file), &compiled)?;
    let (directory, chosen) = (format!("--directory={folder}"), format!("--definition={file}"));
    let at_home = |arguments: &[&str]| {
        let mut command = project.engine(arguments);
        command.current_dir(&project.home).env("ZIRBANA_TIMEOUT", "3s");
        command
    };
    let run = |arguments: &[&str]| CommandOutput::capture(&mut at_home(&iter::chain([directory.as_str(), &chosen], arguments.iter().copied()).collect::<Vec<_>>()));
    let next = |refused: &CommandOutput| refused.stderr.lines().find_map(|line| line.strip_prefix("next: zirbana ")).and_then(shlex::split);
    let _claim = project.claim("production").await?;

    let refused = run(&["apply", "production"])?;
    let advice = next(&refused).ok_or_else(|| format!("{refused:?}"))?;
    let advised = iter::chain(advice.iter().map(String::as_str), ["--json"]).collect::<Vec<_>>();
    let Inspection { holders } = CommandOutput::capture(&mut at_home(&advised))?.report(ExitCode::Ok)?;
    assert_matches!((&refused.status, holders.as_slice()), (Ok(ExitCode::TempFail), [holder]) if holder.host == "laptop", "{refused:?}, then {advised:?}");
    for (text, claiming) in [(&compiled, &["apply", "production"][..]), (&document(&definition()), &["state", "adopt", "production", "machine:web"][..])] {
        let mut piping = at_home(&iter::chain([directory.as_str(), "--definition", "-"], claiming.iter().copied()).collect::<Vec<_>>());
        let piped = CommandOutput::capture(piping.stdin(input(text)?).env("ZIRBANA_MACHINE_WEB_KEY", "trial"))?;
        assert_eq!((&piped.status, next(&piped)), (&Ok(ExitCode::TempFail), None), "no advice can read the same input again: {piped:?}");
    }

    let ended = [run(&["state", "unlock", "production"])?, run(&["apply", "production"])?];
    assert_eq!(ended.each_ref().map(|answer| &answer.status), [&Ok(ExitCode::Ok); 2], "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_program_can_make_the_next_call_of_a_failure_as_it_stands() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize)]
    struct Call {
        name: String,
        arguments: Value,
    }

    let project = Project::new(&[("team/site/backend.ts", r#"export default { schema: "<version>", backend: "tools", environments: [{ id: "environment:production" }] };"#)])?;
    let _claim = project.claim("production").await?;
    let asked = |name: &str, arguments: &Value| {
        let mut command = project.engine(&["internal", "operation", name]);
        CommandOutput::capture(command.envs([("ZIRBANA_DIR", "team"), ("ZIRBANA_TIMEOUT", "5s")]).stdin(input(&arguments.to_string())?))
    };
    let refused = asked(Apply::ID, &json!({ "environment": "production", "in": { "directory": "site" } }))?.report::<OperationResult<Value>>(ExitCode::Ok)?;
    let OperationResult::Failed { failure } = refused else { return Err(format!("{refused:?}").into()) };
    let Call { name, arguments } = serde_path_to_error::deserialize(json!(failure.next))?;
    let inspected = asked(&name, &arguments)?.report::<OperationResult<Inspection>>(ExitCode::Ok)?;
    assert_matches!(&inspected, OperationResult::Completed { result: Inspection { holders } } if holders.len() == 1, "{name} {arguments}");
    Ok(())
}

#[tokio::test]
async fn the_claim_of_a_checkout_is_shown_and_ended_by_the_name_local() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&json!({}))?;
    let run = |arguments: &[&str]| CommandOutput::capture(&mut project.engine(arguments));
    let holders = || run(&["state", "inspect", LOCAL, "--json"])?.report::<Inspection>(ExitCode::Ok).map(|inspection| inspection.holders);
    let _claim = project.claim(LOCAL).await?;
    let before = holders()?;
    let unlocked = run(&["state", "unlock", LOCAL])?;
    assert_matches!((before.as_slice(), &unlocked.status, holders()?.as_slice()), ([_], Ok(ExitCode::Ok), []), "{unlocked:?}");
    Ok(())
}

#[tokio::test]
async fn a_run_that_died_holds_back_no_later_run_of_its_checkout() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&json!({}))?;
    drop(project.claim(LOCAL).await?);
    let next = CommandOutput::capture(&mut project.engine(&["apply"]))?;
    assert_eq!(next.status, Ok(ExitCode::Ok), "{next:?}");
    Ok(())
}
