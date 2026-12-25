use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::env;
use std::process::Stdio;

use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::Winsize;
use tokio::io::{AsyncBufReadExt, BufReader, duplex};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::pty::{Pty, run};

use super::process::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(10);

const SCRIPT: &str = "SCRIPT";

fn caller(case: &str, script: &str) -> Result<Command, Box<dyn Error>> {
    let mut command = Command::new(env::current_exe()?);
    command.args(["--exact", case, "--nocapture"]).env(SCRIPT, script).stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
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

#[tokio::test]
async fn a_command_gets_a_terminal_of_the_callers_size_and_its_signals() -> Result<(), Box<dyn Error>> {
    if let Ok(script) = env::var(SCRIPT) {
        assert_eq!(run(shell(&script), pending::<()>()).await?, Ok(ExitStatus::Exited(3)));
        return Ok(());
    }
    let (pty, peer) = Pty::open(None)?;
    pty.resize(Winsize { ws_row: 31, ws_col: 97, ws_xpixel: 0, ws_ypixel: 0 })?;
    let script = "trap 'kill $!; echo ended; exit 3' TERM; sleep 60 & stty size <&1; wait";
    let mut child = caller("pty::a_command_gets_a_terminal_of_the_callers_size_and_its_signals", script)?.stdout(peer).spawn()?;
    let (output, shown) = duplex(4096);
    let relaying = pty.relay(output, pending());
    let signalling = async {
        let mut shown = BufReader::new(shown);
        until(&mut shown, "31 97").await?;
        kill_process(child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the caller runs")?, Signal::TERM)?;
        until(&mut shown, "ended").await?;
        Ok::<_, Box<dyn Error>>(child.wait().await?.exit_ok()?)
    };
    let (relayed, signalled) = timeout(DEADLINE, async { tokio::join!(relaying, signalling) }).await?;
    signalled?;
    Ok(relayed?)
}
