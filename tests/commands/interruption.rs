use core::{assert_matches, error::Error, pin::pin};
use std::io;
use std::process::Stdio;

use futures::FutureExt;
use rstest::rstest;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use sysexits::ExitCode;
use tokio::io::{AsyncReadExt, copy, sink};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::requests::runs::Action;
use zirbana_deployment::runs::{RunHandle, RunReport, RunState};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_state::Holder;

use super::{CommandOutput, ProcessFifo, Project, wait_for_eof};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Inspection {
    holders: Vec<Holder>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HOLDING: &str = r#"apps: [{ id: "app:web", source: { node: { path: "./web" } }, resources: { db: { postgres: {} } } }]"#;

const MACHINE: &str = r#"environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "127.0.0.1", port: 1 } } }] }]"#;

const DEADLINE: (&str, &str) = ("ZIRBANA_TIMEOUT", "2s");

async fn interrupted<Peer>(command: &mut Command, signal: Option<Signal>, ready: impl Future<Output = io::Result<Peer>>) -> io::Result<(CommandOutput, Peer)> {
    let engine = command.envs(signal.is_none().then_some(DEADLINE)).kill_on_drop(true).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = engine.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(io::ErrorKind::NotFound)?;
    let mut ended = pin!(engine.wait_with_output());
    let peer = tokio::select! {
        biased;
        output = &mut ended => Err(io::Error::other(format!("ended before the request: {:?}", CommandOutput::from(output?)))),
        peer = ready => peer,
    }?;
    signal.map(|signal| kill_process(pid, signal)).transpose()?;
    Ok((CommandOutput::from(ended.await?), peer))
}

async fn interrupt_at_docker(project: &Project, arguments: &[&str], signal: Option<Signal>) -> io::Result<(CommandOutput, UnixStream)> {
    let docker = UnixListener::bind(project.docker())?;
    let request = async {
        let (mut asking, _) = docker.accept().await?;
        asking.read_u8().await?;
        Ok(asking)
    };
    interrupted(&mut Command::from(project.engine(arguments)), signal, request).await
}

async fn expired(command: &mut Command) -> io::Result<CommandOutput> {
    let answer = timeout(ProcessFifo::TIMEOUT, command.envs([DEADLINE]).kill_on_drop(true).output()).await??;
    Ok(CommandOutput::from(answer))
}

async fn foreground(command: &[&str], signal: Option<Signal>) -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let stopped = async {
        let (answer, mut asking) = interrupt_at_docker(&project, command, signal).await?;
        copy(&mut asking, &mut sink()).await?;
        Ok::<_, io::Error>(answer)
    };
    let answer = timeout(ProcessFifo::TIMEOUT, stopped).await??;
    assert_matches!((answer.status, answer.stdout.as_bytes()), (Ok(ExitCode::TempFail), []), "{command:?} at {signal:?}: {answer:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STARTUP]

#[rstest]
#[tokio::test]
async fn a_command_waiting_on_docker_ends_as_a_temporary_failure_and_hangs_up(
    #[values(
        &["up"],
        &["plan"],
        &["exec", "app:web", "--", "true"],
        &["connect", "app:web/database:db"],
        &["logs", "app:web"],
        &["metrics"], &["prune"]
    )]
    command: &[&str],
    #[values(Signal::INT, Signal::TERM)] signal: Signal,
) -> io::Result<()> {
    foreground(command, Some(signal)).await
}

#[rstest]
#[tokio::test]
async fn a_command_past_its_time_stops_waiting_on_docker(#[values(&["up"], &["plan"], &["exec", "app:web", "--", "true"], &["prune"], &["rebind", "former"])] command: &[&str]) -> io::Result<()> {
    foreground(command, None).await
}

#[rstest]
#[tokio::test]
async fn an_interrupted_apply_returns_the_run_to_cancel_and_follow(#[values(Signal::INT, Signal::TERM)] signal: Signal) -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let (answer, mut asking) = timeout(ProcessFifo::TIMEOUT, interrupt_at_docker(&project, &["apply", "--json"], Some(signal))).await??;
    let RunHandle { id: run, environment } = answer.report(ExitCode::TempFail)?;
    let mut discard = sink();
    let mut disconnected = pin!(copy(&mut asking, &mut discard));
    let early = disconnected.as_mut().now_or_never();
    let id = run.to_string();
    let report = async |action: Action| {
        let command = project.engine(&["run", &action.to_string(), &id, "--json"]);
        let output = timeout(ProcessFifo::TIMEOUT, Command::from(command).kill_on_drop(true).output()).await??;
        CommandOutput::from(output).report::<RunReport>(ExitCode::Ok)
    };
    let cancelled = report(Action::Cancel).await?;
    assert_matches!(early, None, "worker of run {run} after {signal:?}");
    assert_eq!((cancelled.run.id, &cancelled.run.environment, environment.as_ref()), (run, &environment, LOCAL), "{cancelled:?}");
    assert_matches!(cancelled.status, RunState::Cancelling | RunState::Cancelled { .. }, "{cancelled:?}");
    let ended = report(Action::Follow).await?;
    timeout(ProcessFifo::TIMEOUT, disconnected).await??;
    assert_eq!((ended.run.id, ended.end), (run, Some(ended.cursor)), "{ended:?}");
    assert_matches!(&ended.status, RunState::Cancelled { failure: Some(failure) } if failure.cancelled, "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn exec_stops_waiting_for_checkout_state_at_its_startup_deadline() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(HOLDING)?;
    let backend = literal!(Name, "tools");
    let owner = checkout(&backend, &fs_err::canonicalize(&project.folder)?);
    let state = EngineHome::User(project.home.path()).path(Location::Checkout { project: &owner.name }).join(backend.as_ref()).join(LOCAL);
    fs_err::create_dir_all(&state)?;
    mkfifoat(CWD, state.join("head"), Mode::RWXU)?;
    let result = expired(&mut Command::from(project.engine(&["exec", "app:web", "--", "touch", "started"]))).await?;
    assert_eq!((result.status, fs_err::exists(project.path("web/started"))?), (Ok(ExitCode::TempFail), false), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_past_its_time_stops_waiting_for_the_readers_of_its_file() -> io::Result<()> {
    let project = Project::declaring("")?;
    let _readers = ProcessFifo::new(project.folder.path())?;
    let answer = expired(&mut Command::from(project.engine(&["state", "share", "alive"]))).await?;
    assert_matches!((answer.status, answer.stdout.as_bytes()), (Ok(ExitCode::TempFail), []), "{answer:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_past_its_time_stops_waiting_to_claim_an_address() -> io::Result<()> {
    let project = Project::declaring(MACHINE)?;
    let path = EngineHome::User(project.home.path()).path(Location::Directory(Directory::Store)).join("~lock");
    let _writing = Lock::try_acquire(&path, Access::Exclusive)?.ok_or(io::ErrorKind::WouldBlock)?;
    let answer = expired(Command::from(project.engine(&["state", "adopt", "production", "machine:web"])).env("ZIRBANA_MACHINE_WEB_KEY", "trial")).await?;
    assert_matches!((answer.status, answer.stdout.as_bytes()), (Ok(ExitCode::TempFail), []), "{answer:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_definition_ends_with_the_command_that_evaluates_it(#[values(Signal::INT, Signal::TERM)] signal: Signal) -> io::Result<()> {
    let source = format!(r#"import {{ spawnSync }} from "node:child_process"; spawnSync("sh", ["-c", "{}"]); export default {{ schema: "<version>", backend: "tools" }};"#, ProcessFifo::HOLDING);
    let project = Project::new(&[("backend.ts", &source)])?;
    let scratch = tempfile::TempDir::new()?;
    let fifo = ProcessFifo::new(project.folder.path())?;
    let mut engine = Command::from(project.engine(&["config"]));
    let ready = async { spawn_blocking(move || fifo.wait_for_writer()).await? };
    let (answer, holders) = timeout(ProcessFifo::TIMEOUT, interrupted(engine.env("TMPDIR", scratch.path()), Some(signal), ready)).await??;
    spawn_blocking(move || wait_for_eof(holders)).await??;
    let left = fs_err::read_dir(scratch.path())?.next().transpose()?;
    assert_matches!((answer.status, answer.stdout.as_bytes(), left), (Ok(ExitCode::TempFail), [], None), "{signal:?}: {answer:?}");
    Ok(())
}

// --- [CLAIMS]

#[test]
fn a_run_that_died_holds_back_no_later_run_of_its_checkout() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    drop(project.claim(LOCAL)?);
    let next = CommandOutput::capture(&mut project.engine(&["apply"]))?;
    assert_eq!(next.status, Ok(ExitCode::Ok), "{}", next.stderr);
    Ok(())
}

#[test]
fn the_claim_of_a_checkout_is_named_and_ended_as_local() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    let _claim = project.claim(LOCAL)?;
    let holders = || CommandOutput::capture(&mut project.engine(&["state", "inspect", LOCAL, "--json"]))?.report::<Inspection>(ExitCode::Ok);
    let before = holders()?;
    let ended = CommandOutput::capture(&mut project.engine(&["state", "unlock", LOCAL]))?;
    assert_matches!((before.holders.as_slice(), ended.status, holders()?.holders.as_slice()), ([_], Ok(ExitCode::Ok), []), "{ended:?}");
    Ok(())
}
