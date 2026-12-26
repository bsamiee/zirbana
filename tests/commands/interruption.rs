use core::error::Error;
use std::process::{Child, Stdio};
use std::{io, os::unix::net::UnixListener};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::LOCAL;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::runs::{RunReport, RunState};
use zirbana_filesystem::locks::{Access, Lock};

use super::{CommandOutput, ProcessFifo, Project, parse_json, wait_for_eof};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOLDING: &str = r#"apps: [
    { id: "app:web", source: { node: { path: "./web" } }, resources: { db: { postgres: {} } } },
    { id: "app:site", source: { node: { path: "./site" } } },
]"#;

const MACHINE: &str = r#"environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "127.0.0.1", port: 1 } } }] }]"#;

fn send(engine: &Child, signal: Signal) -> io::Result<()> { Ok(kill_process(Pid::from_child(engine), signal)?) }

fn receipt(text: &str, environment: &str) -> io::Result<Uuid> {
    text.strip_prefix("run ")
        .and_then(|receipt| receipt.strip_suffix(&format!(" in {environment}\n")))
        .ok_or_else(|| io::Error::other(format!("expected a run receipt for {environment}, got {text:?}")))?
        .parse()
        .map_err(io::Error::other)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn a_command_waiting_on_docker_ends_as_a_temporary_failure_and_hangs_up(
    #[values(
        &["up"],
        &["plan"],
        &["apply"],
        &["exec", "app:web", "--", "true"],
        &["connect", "app:web/database:db"],
        &["logs", "app:web"],
        &["metrics"], &["prune"]
    )]
    command: &[&str],
    #[values(Signal::INT, Signal::TERM)] signal: Signal,
) -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let docker = UnixListener::bind(project.docker())?;
    let engine = project.engine(command).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (asking, _) = docker.accept()?;
    send(&engine, signal)?;
    let answer = CommandOutput::from(engine.wait_with_output()?);
    assert_eq!(answer.status, Some(75), "{command:?} at {signal:?}: {}", answer.stderr);
    match command {
        ["apply"] => {
            let run = receipt(&answer.stdout, LOCAL)?;
            assert!(answer.stderr.starts_with(&format!("error: run {run}: `apply` received the signal")), "{}", answer.stderr);
            let report = |action| {
                let output = CommandOutput::capture(&mut project.engine(&["--timeout", "10s", "run", action, &run.to_string(), "--json"]))?;
                assert_eq!(output.status, Some(0), "{output:?}");
                read::<RunReport>(output.stdout.as_bytes()).map_err(io::Error::other)
            };
            let cancelled = report("cancel")?;
            assert_eq!((cancelled.run.id, cancelled.run.environment.as_ref()), (run, LOCAL));
            assert!(matches!(cancelled.status, RunState::Cancelling | RunState::Cancelled { .. }), "{cancelled:?}");
            let ended = report("follow")?;
            assert_eq!((ended.run.id, ended.end), (run, Some(ended.cursor)));
            assert!(matches!(&ended.status, RunState::Cancelled { failure: Some(failure) } if failure.cancelled), "{ended:?}");
        }
        _ => assert!(answer.stdout.is_empty(), "{command:?} at {signal:?}: {answer:?}"),
    }
    drop(asking);
    Ok(())
}

#[rstest]
fn a_command_past_its_time_stops_waiting_on_docker(#[values(&["up"], &["plan"], &["exec", "app:web", "--", "true"], &["prune"], &["rebind", "former"])] command: &[&str]) -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let _docker = UnixListener::bind(project.docker())?;
    let answer = CommandOutput::capture(project.engine(&["--timeout", "2s"]).args(command))?;
    assert_eq!((answer.status, answer.stdout.as_str()), (Some(75), ""), "{command:?}: {}", answer.stderr);
    Ok(())
}

#[test]
fn a_command_past_its_time_stops_waiting_for_the_readers_of_its_file() -> io::Result<()> {
    let project = Project::declaring("")?;
    let _readers = ProcessFifo::new(project.folder.path())?;
    let answer = CommandOutput::capture(&mut project.engine(&["--timeout", "2s", "state", "share", "alive"]))?;
    assert_eq!((answer.status, answer.stdout.as_str()), (Some(75), ""), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_command_past_its_time_stops_waiting_to_claim_an_address() -> io::Result<()> {
    let project = Project::declaring(MACHINE)?;
    let _writing = Lock::acquire(&EngineHome::User(project.home.path()).path(Location::Directory(Directory::Store)).join("~lock"), Access::Exclusive)?;
    let answer = CommandOutput::capture(project.engine(&["--timeout", "2s", "state", "adopt", "production", "machine:web"]).env("ZIRBANA_MACHINE_WEB_KEY", "trial"))?;
    assert_eq!((answer.status, answer.stdout.as_str(), answer.stderr.contains("`state adopt`")), (Some(75), "", true), "{}", answer.stderr);
    Ok(())
}

#[rstest]
fn a_definition_ends_with_the_command_that_evaluates_it(#[values(Signal::INT, Signal::TERM)] signal: Signal) -> io::Result<()> {
    let source = format!(r#"import {{ spawnSync }} from "node:child_process"; spawnSync("sh", ["-c", "{}"]); export default {{ schema: "<version>", backend: "tools" }};"#, ProcessFifo::HOLDING);
    let project = Project::new(&[("backend.ts", &source)])?;
    let scratch = tempfile::TempDir::new()?;
    let fifo = ProcessFifo::new(project.folder.path())?;
    let engine = project.engine(&["config"]).env("TMPDIR", scratch.path()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let holders = fifo.wait_for_writer()?;
    send(&engine, signal)?;
    let answer = CommandOutput::from(engine.wait_with_output()?);
    wait_for_eof(holders)?;
    let left = fs_err::read_dir(scratch.path())?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!((answer.status, answer.stdout.as_str(), left.len()), (Some(75), "", 0), "{signal:?}: {}, left {left:?}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::environment(MACHINE, &["state", "adopt", "production", "machine:web"], "machine:web in `production` is claimed")]
#[case::whole_environment(r#"environments: [{ id: "environment:production" }]"#, &["apply", "production"], "`production` is claimed")]
fn the_command_a_refused_claim_advises_names_its_holder_and_ends_nothing(#[case] definition: &str, #[case] claiming: &[&str], #[case] told: &str) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(definition)?;
    let _claim = project.claim("production")?;
    let refused = CommandOutput::capture(&mut project.engine(claiming))?;
    let next = refused.stderr.lines().find_map(|line| line.strip_prefix("next: zirbana ")).unwrap_or_default().split_whitespace().collect::<Vec<_>>();
    let prefix = match claiming {
        ["apply", environment] => format!("error: run {}: ", receipt(&refused.stdout, environment)?),
        _ => "error: ".to_owned(),
    };
    let message = refused.stderr.strip_prefix(&prefix).unwrap_or_default();
    assert_eq!((refused.status, next.is_empty(), message.starts_with(told), message.contains("by 1000 on laptop")), (Some(75), false, true, true), "{}", refused.stderr);
    let advised = CommandOutput::capture(&mut project.engine(&next))?;
    let again = CommandOutput::capture(&mut project.engine(claiming))?;
    assert_eq!((advised.status, advised.stdout.contains("Claimed since"), again.status), (Some(0), true, Some(75)), "`{}` answered {advised:?}, and then: {}", next.join(" "), again.stderr);
    Ok(())
}

#[test]
fn a_run_that_died_holds_back_no_later_run_of_its_checkout() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    drop(project.claim(LOCAL)?);
    let next = CommandOutput::capture(&mut project.engine(&["apply"]))?;
    assert_eq!(next.status, Some(0), "{}", next.stderr);
    Ok(())
}

#[test]
fn the_claim_of_a_checkout_is_named_and_ended_as_local() -> Result<(), Box<dyn Error>> {
    let project = Project::declaring("")?;
    let _claim = project.claim(LOCAL)?;
    let holders = || {
        let inspected = parse_json(&CommandOutput::capture(&mut project.engine(&["state", "inspect", LOCAL, "--json"]))?.stdout)?;
        Ok::<_, io::Error>(inspected.get("holders").and_then(Value::as_array).map(Vec::len))
    };
    let before = holders()?;
    let ended = CommandOutput::capture(&mut project.engine(&["state", "unlock", LOCAL]))?;
    assert_eq!((before, ended.status, holders()?), (Some(1), Some(0), Some(0)), "{ended:?}");
    Ok(())
}

#[rstest]
fn a_command_ends_with_the_exec_that_started_it(#[values(Signal::TERM, Signal::HUP)] signal: Signal) -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let fifo = ProcessFifo::new(&project.path("site"))?;
    let engine = project.engine(&["exec", "app:site", "--", "sh", "-c", "exec 3>alive; echo holding >&3; exec sleep 600"]).spawn()?;
    let holders = fifo.wait_for_writer()?;
    send(&engine, signal)?;
    engine.wait_with_output()?;
    wait_for_eof(holders)
}

#[test]
fn an_open_exec_outlives_the_time_its_preparation_may_take() -> io::Result<()> {
    let project = Project::declaring(HOLDING)?;
    let answer = CommandOutput::capture(&mut project.engine(&["--timeout", "3s", "exec", "app:site", "--", "sh", "-c", "sleep 4; echo done"]))?;
    assert_eq!(answer, CommandOutput { status: Some(0), stdout: "done\n".to_owned(), stderr: String::new() });
    Ok(())
}
