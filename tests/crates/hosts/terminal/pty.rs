use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::fs::File;
use std::process::Stdio;
use std::{env, io, thread};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::Winsize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, duplex, sink};
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_terminal::process::{ExitStatus, Group, run};
use zirbana_terminal::pty::Pty;

use super::process::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

const GRACE: Duration = Duration::from_secs(1);

const SCRIPT: &str = "SCRIPT";

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stopped,
    KilledInRun,
    KilledInCapture,
}

fn caller(script: &str) -> Result<Command, Box<dyn Error>> {
    let case = thread::current().name().map(str::to_owned).ok_or("a test runs on a thread of its name")?;
    let mut command = Command::new(env::current_exe()?);
    command.args(["--exact", &case, "--nocapture"]).env(SCRIPT, script).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    Ok(command)
}

async fn until(lines: &mut (impl AsyncBufReadExt + Unpin), wanted: &str) -> Result<(), Box<dyn Error>> {
    let mut line = String::new();
    while line.trim_end() != wanted {
        line.clear();
        (lines.read_line(&mut line).await? > 0).then_some(()).ok_or_else(|| format!("the output ended before `{wanted}`"))?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::terminate(Signal::TERM, "TERM")]
#[case::hang_up(Signal::HUP, "HUP")]
#[case::interrupt(Signal::INT, "INT")]
#[case::quit(Signal::QUIT, "QUIT")]
#[tokio::test]
async fn a_command_gets_the_terminal_of_its_caller_and_its_signals(#[case] signal: Signal, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    if let Ok(script) = env::var(SCRIPT) {
        assert_eq!(run(shell(&script), GRACE, pending::<()>()).await?, Ok(ExitStatus::Exited(3)));
        return Ok(());
    }
    let (pty, peer) = Pty::open()?;
    pty.resize(Winsize { ws_row: 31, ws_col: 97, ws_xpixel: 0, ws_ypixel: 0 })?;
    let script = r#"for name in TERM HUP INT QUIT; do trap "echo $name; exit 3" $name; done; stty size <&1; while :; do sleep 0.01; done"#;
    let mut child = caller(script)?.stdout(peer).spawn()?;
    let (output, shown) = duplex(4096);
    let relaying = pty.relay(output, pending());
    let signalling = async {
        let mut shown = BufReader::new(shown);
        until(&mut shown, "31 97").await?;
        kill_process(child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the caller runs")?, signal)?;
        until(&mut shown, name).await?;
        Ok::<_, Box<dyn Error>>(child.wait().await?.exit_ok()?)
    };
    let (relayed, signalled) = timeout(DEADLINE, async { tokio::join!(relaying, signalling) }).await?;
    signalled?;
    Ok(relayed?)
}

#[rstest]
#[case::it_is_stopped(Ending::Stopped, "", "")]
#[case::the_caller_of_run_is_killed(Ending::KilledInRun, "echo cleaned >&9; exit", "cleaned\n")]
#[case::the_caller_of_run_is_killed_and_it_ignores_term(Ending::KilledInRun, "", "")]
#[case::the_caller_of_capture_is_killed(Ending::KilledInCapture, "echo cleaned >&9; exit", "cleaned\n")]
#[case::the_caller_of_capture_is_killed_and_it_ignores_term(Ending::KilledInCapture, "", "")]
#[tokio::test]
async fn a_command_ends_with_every_process_it_started_when(#[case] ending: Ending, #[case] on_term: &str, #[case] written: &str) -> Result<(), Box<dyn Error>> {
    if let Ok(script) = env::var(SCRIPT) {
        match ending {
            Ending::Stopped => {
                let mut started = pipe::OpenOptions::new().open_receiver("started")?;
                assert_eq!(run(shell(&script), GRACE, async { started.read_u8().await.is_ok() }).await?, Err(true));
            }
            Ending::KilledInRun => assert_eq!(run(shell(&script), GRACE, pending::<()>()).await?, Err(())),
            Ending::KilledInCapture => assert_eq!(Group::capture(&mut shell(&script), None, (sink(), sink()), GRACE, pending::<()>()).await?, Err(())),
        }
        return Ok(());
    }
    let folder = tempfile::TempDir::new()?;
    Command::new("mkfifo").arg("started").arg("held").current_dir(&folder).status().await?.exit_ok()?;
    let started = folder.path().join("started");
    let (mut starting, starter) = (pipe::OpenOptions::new().open_receiver(&started)?, pipe::OpenOptions::new().open_sender(&started)?);
    let held = pipe::OpenOptions::new().open_receiver(folder.path().join("held"))?;
    let script = format!("exec 9>held; trap '{on_term}' TERM; sleep 60 & echo >started; wait");
    let mut child = caller(&script)?.stdout(Stdio::null()).current_dir(&folder).spawn()?;
    match ending {
        Ending::Stopped => timeout(DEADLINE, child.wait()).await??.exit_ok()?,
        Ending::KilledInRun | Ending::KilledInCapture => {
            timeout(DEADLINE, starting.read_u8()).await??;
            child.kill().await?;
        }
    }
    drop((starting, starter));
    let held = File::from(held.into_blocking_fd()?);
    let read = timeout(DEADLINE, spawn_blocking(move || io::read_to_string(held))).await???;
    assert_eq!(read, written, "written before every process closed what it opened");
    Ok(())
}
