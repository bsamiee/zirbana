use core::future::{pending, ready};
use core::{error::Error, time::Duration};
use std::{io, os::fd::AsFd, process::Stdio};

use rstest::rstest;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::io::write;
use rustix::process::{Pid, Signal, getpgid, getpid, ioctl_tiocsctty, kill_process, setsid};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, sink};
use tokio::net::unix::pipe;
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana_terminal::TerminalError;
use zirbana_terminal::process::{ExitStatus, Streams, run};
use zirbana_terminal::standard_streams::Reader;

use super::super::pty;
use super::{DEADLINE, caller, held_group, shell};

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(1);
const REPORT_TERM: &str = "echo $$ >&9; exit";

#[derive(Debug, Clone, Copy)]
enum Launch {
    Foreground,
    Capture,
}

impl Launch {
    async fn start<Reason>(self, command: Command, grace: Duration, stopped: impl Future<Output = Reason>) -> Result<Result<ExitStatus, Reason>, TerminalError> {
        let (mut stdout, mut stderr) = (sink(), sink());
        let streams = match self {
            Self::Foreground => Streams::Inherited,
            Self::Capture => Streams::Copied { input: None, stdout: &mut stdout, stderr: &mut stderr },
        };
        run(command, streams, grace, stopped).await
    }
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stopped,
    StoppedAndDropped,
    Dropped(Launch),
    Killed(Launch),
}

fn pid(child: &Child) -> io::Result<Pid> { child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("the caller already exited")) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LAUNCH]

#[tokio::test]
async fn an_existing_interruption_precedes_program_lookup_and_signal_registration() -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let folder = tempfile::TempDir::new()?;
        let missing = folder.path().join("missing");
        let reason = io::ErrorKind::ConnectionAborted;
        let outcome = run(Command::new(&missing), Streams::Inherited, GRACE, ready(reason)).await?;
        assert_eq!(outcome, Err(reason), "interruption before starting {}", missing.display());
        drop(folder);
        kill_process(getpid(), Signal::TERM)?;
        return Ok(());
    };
    let status = timeout(DEADLINE, command.status()).await??;
    assert_eq!(ExitStatus::from(status), ExitStatus::Signalled(Signal::TERM.as_raw()), "the caller retained its TERM disposition");
    Ok(())
}

#[tokio::test]
async fn a_missing_program_fails_before_its_grace_period_expires() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let missing = folder.path().join("missing");
    let failed = timeout(DEADLINE, run(Command::new(&missing), Streams::Inherited, DEADLINE * 2, pending::<()>())).await?;
    assert_eq!(failed.map_err(|error| error.kind()), Err(io::ErrorKind::NotFound), "{}", missing.display());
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
    let (status, closed) = timeout(DEADLINE, async { tokio::join!(run(command, Streams::Inherited, GRACE, pending::<()>()), respond) }).await?;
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
        assert_eq!(run(program, Streams::Inherited, GRACE, pending::<()>()).await?, Ok(status), "status after {signal:?}");
        return Ok(());
    };
    let (controller, peer) = pty::open()?;
    let (rows, columns) = (31, 97);
    pty::resize(&controller, rows, columns)?;
    let mut shown = BufReader::new(Reader::from_fd(controller.as_fd())?).lines();
    let mut child = command.process_group(0).stdin(Stdio::piped()).stderr(peer).spawn()?;
    drop(command);
    let input = child.stdin.take().ok_or("missing command input")?;
    let size = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing terminal size")?;
    let leader = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing command PID")?;
    let caller = pid(&child)?;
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
        assert_eq!(run(shell(COUNT), Streams::Inherited, GRACE, pending::<()>()).await?, Ok(ExitStatus::Exited(0)), "the command that counts");
        return Ok(());
    };
    let (controller, peer) = pty::open()?;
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

// --- [DESCENDANTS]

#[rstest]
#[case::it_is_stopped(Ending::Stopped, Some(REPORT_TERM))]
#[case::it_is_stopped_and_ignores_term(Ending::Stopped, None)]
#[case::it_is_stopped_and_run_is_dropped_before_the_grace_period_ends(Ending::StoppedAndDropped, None)]
#[case::run_is_dropped(Ending::Dropped(Launch::Foreground), None)]
#[case::capture_is_dropped(Ending::Dropped(Launch::Capture), None)]
#[case::the_caller_of_run_is_killed(Ending::Killed(Launch::Foreground), Some(REPORT_TERM))]
#[case::the_caller_of_run_is_killed_and_it_ignores_term(Ending::Killed(Launch::Foreground), None)]
#[case::the_caller_of_capture_is_killed(Ending::Killed(Launch::Capture), Some(REPORT_TERM))]
#[case::the_caller_of_capture_is_killed_and_it_ignores_term(Ending::Killed(Launch::Capture), None)]
#[tokio::test]
async fn a_command_ends_with_every_process_it_started_when(#[case] ending: Ending, #[case] trap: Option<&str>) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let mut program = shell(
            r#"
                test ! -e /proc/self/comm || printf 'job\n) S 1' >/proc/self/comm || exit
                exec 9>held
                trap "$0" TERM
                ($(command -v setsid) cat <idle >&9 2>&- &)
                (echo $$; exec cat) <idle >&9 &
                wait"#,
        );
        program.arg(trap.unwrap_or_default());
        let mut stop = unix::signal(SignalKind::user_defined1())?;
        match ending {
            Ending::Stopped => assert_eq!(run(program, Streams::Inherited, GRACE, stop.recv()).await?, Err(Some(())), "stopping the command"),
            Ending::StoppedAndDropped => {
                let (reached, stopping) = oneshot::channel();
                let stopped = async {
                    stop.recv().await;
                    reached.send(())
                };
                tokio::select! {
                    reached = stopping => reached?,
                    result = run(program, Streams::Inherited, DEADLINE * 4, stopped) => return Err(format!("command ended before drop: {:?}", result?).into()),
                }
            }
            Ending::Dropped(launch) => tokio::select! {
                Some(()) = stop.recv() => (),
                result = launch.start(program, GRACE, pending::<()>()) => return Err(format!("command ended before drop: {:?}", result?).into()),
            },
            Ending::Killed(launch) => return Err(format!("caller survived launch: {:?}", launch.start(program, GRACE, pending::<()>()).await?).into()),
        }
        return stop.recv().await.ok_or_else(|| "missing release after cleanup".into());
    };
    let (folder, release) = held_group()?;
    let held = folder.path().join("held");
    mkfifoat(CWD, &held, Mode::RUSR | Mode::WUSR)?;
    let mut observer = Command::new("cat").arg(held).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut events = BufReader::new(observer.stdout.take().ok_or("missing FIFO output")?).lines();
    let mut child = command.current_dir(&folder).spawn()?;
    let leader = timeout(DEADLINE, events.next_line()).await??.ok_or("the descendant did not start")?.parse::<u32>()?;
    let closed = async {
        timeout(DEADLINE, observer.wait()).await??.exit_ok()?;
        Ok::<_, Box<dyn Error>>(())
    };
    match ending {
        Ending::Stopped | Ending::StoppedAndDropped | Ending::Dropped(_) => {
            let caller = pid(&child)?;
            kill_process(caller, Signal::USR1)?;
            closed.await?;
            kill_process(caller, Signal::USR1)?;
            timeout(DEADLINE, child.wait()).await??.exit_ok()?;
        }
        Ending::Killed(_) => {
            child.kill().await?;
            closed.await?;
        }
    }
    drop(release);
    let cleaned = events.next_line().await?.map(|line| line.parse::<u32>()).transpose()?;
    assert_eq!(cleaned, trap.map(|_| leader), "TERM handler before the last writer exited after {ending:?}");
    Ok(())
}
