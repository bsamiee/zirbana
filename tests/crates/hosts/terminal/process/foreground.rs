use core::future::{pending, ready};
use core::{error::Error, time::Duration};
use std::{io, os::fd::AsFd, process::Stdio};

use rstest::rstest;
use rustix::io::write;
use rustix::process::{Pid, Signal, getpgid, ioctl_tiocsctty, kill_process, setsid};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_terminal::process::{ExitStatus, run};
use zirbana_terminal::standard_streams::Reader;

use super::{DEADLINE, caller, shell};
use crate::{open_terminal, resize};

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(1);

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LAUNCH]

#[tokio::test]
async fn a_missing_program_fails_at_once_unless_its_stop_came_first() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let missing = || Command::new(folder.path().join("missing"));
    let failed = timeout(DEADLINE, run(missing(), None, DEADLINE * 2, pending::<()>())).await?;
    assert_eq!(failed.map_err(|error| error.kind()), Err(io::ErrorKind::NotFound));
    assert_eq!(run(missing(), None, GRACE, ready("stopped")).await?, Err("stopped"), "nobody looks for a program whose stop came first");
    Ok(())
}

// --- [REDIRECTION]

#[tokio::test]
async fn a_command_can_close_its_output_before_its_input_ends() -> Result<(), Box<dyn Error>> {
    let (input, response) = io::pipe()?;
    let (output, writer) = io::pipe()?;
    let mut command = shell("exec >&-; read -r reply");
    command.stdin(input).stdout(writer);
    let respond = async move {
        let mut output = pipe::Receiver::from_owned_fd(output.into())?;
        let mut response = pipe::Sender::from_owned_fd(response.into())?;
        let closed = output.read(&mut [0]).await?;
        response.write_u8(b'\n').await?;
        Ok::<_, io::Error>(closed)
    };
    let (status, closed) = timeout(DEADLINE, async { tokio::join!(run(command, None, GRACE, pending::<()>()), respond) }).await?;
    assert_eq!((status?, closed?), (Ok(ExitStatus::Exited(0)), 0), "the caller saw EOF before answering the command");
    Ok(())
}

// --- [SIGNALS]

#[rstest]
#[case::terminate(Signal::TERM, ExitStatus::Signalled(Signal::KILL.as_raw()))]
#[case::hang_up(Signal::HUP, ExitStatus::Exited(3))]
#[case::interrupt(Signal::INT, ExitStatus::Exited(3))]
#[tokio::test]
async fn a_command_gets_the_terminal_of_its_caller_and_its_signals(#[case] signal: Signal, #[case] status: ExitStatus) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let terminal = io::stderr().as_fd().try_clone_to_owned()?;
        let mut program = shell(r#"trap 'exit 3' "$0"; trap 'kill -KILL $$' TERM; stty size <&1; echo $$ >&2; read -r reply"#);
        program.arg(signal.as_raw().to_string()).stdout(terminal);
        assert_eq!(run(program, None, GRACE, pending::<()>()).await?, Ok(status), "status after {signal:?}");
        return Ok(());
    };
    let (controller, peer) = open_terminal()?;
    let (rows, columns) = (31, 97);
    resize(&controller, rows, columns)?;
    let mut shown = BufReader::new(Reader::from_fd(controller.as_fd())?).lines();
    let mut child = command.process_group(0).stdin(Stdio::piped()).stderr(peer).spawn()?;
    drop(command);
    let input = child.stdin.take().ok_or("missing command input")?;
    let size = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing terminal size")?;
    let leader = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing command PID")?;
    let caller = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the caller already exited")?;
    let leader = Pid::from_raw(leader.parse()?).ok_or("the command runs")?;
    assert_eq!(getpgid(Some(leader))?, caller, "the command shares the caller's process group");
    assert_eq!(size.split_whitespace().map(str::parse).collect::<Result<Vec<u16>, _>>()?, [rows, columns], "window after redirect");
    kill_process(caller, signal)?;
    timeout(DEADLINE, child.wait()).await??.exit_ok()?;
    drop(input);
    Ok(())
}

#[tokio::test]
async fn an_interrupt_typed_at_the_terminal_reaches_a_command_once() -> Result<(), Box<dyn Error>> {
    const COUNT: &str = "count=0; trap 'count=$((count + 1))' INT; echo up >&2; while test $count -eq 0; do sleep 0.01; done; sleep 0.3; echo $count >&2";
    let Some(mut command) = caller()? else {
        setsid()?;
        ioctl_tiocsctty(io::stderr())?;
        assert_eq!(run(shell(COUNT), None, GRACE, pending::<()>()).await?, Ok(ExitStatus::Exited(0)), "the command that counts");
        return Ok(());
    };
    let (controller, peer) = open_terminal()?;
    let mut shown = BufReader::new(Reader::from_fd(controller.as_fd())?).lines();
    let mut child = command.stderr(peer).spawn()?;
    drop(command);
    timeout(DEADLINE, shown.next_line()).await??.ok_or("the command did not start")?;
    write(&controller, b"\x03")?;
    let counted = timeout(DEADLINE, shown.next_line()).await??.ok_or("the command ended without a count")?;
    timeout(DEADLINE, child.wait()).await??.exit_ok()?;
    assert_eq!(counted.trim_start_matches("^C"), "1", "interrupts the command received");
    Ok(())
}
