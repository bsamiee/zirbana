use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::fs::File;
use std::io::Read;
use std::process::Stdio;
use std::{env, thread};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::Winsize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, duplex};
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_terminal::process::{ExitStatus, run};
use zirbana_terminal::pty::Pty;

use super::process::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

const SCRIPT: &str = "SCRIPT";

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
        assert_eq!(run(shell(&script), pending::<()>()).await?, Ok(ExitStatus::Exited(3)));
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

#[tokio::test]
async fn a_stopped_command_ends_with_every_process_it_started() -> Result<(), Box<dyn Error>> {
    if let Ok(script) = env::var(SCRIPT) {
        let mut started = pipe::OpenOptions::new().open_receiver("started")?;
        assert_eq!(run(shell(&script), async { started.read_u8().await.is_ok() }).await?, Err(true));
        return Ok(());
    }
    let folder = tempfile::TempDir::new()?;
    Command::new("mkfifo").arg("started").arg("held").current_dir(&folder).status().await?.exit_ok()?;
    let started = folder.path().join("started");
    let ends = (pipe::OpenOptions::new().open_receiver(&started)?, pipe::OpenOptions::new().open_sender(&started)?);
    let held = pipe::OpenOptions::new().open_receiver(folder.path().join("held"))?;
    let script = "exec 9>held; sleep 60 & echo >started; wait";
    let status = timeout(DEADLINE, caller(script)?.stdout(Stdio::null()).current_dir(&folder).status()).await??;
    drop(ends);
    status.exit_ok()?;
    let mut held = File::from(held.into_blocking_fd()?);
    let ended = timeout(DEADLINE, spawn_blocking(move || held.read_to_end(&mut Vec::new()))).await???;
    assert_eq!(ended, 0, "a process still holds what it opened");
    Ok(())
}
