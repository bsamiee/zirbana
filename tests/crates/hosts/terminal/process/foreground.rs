use core::future::{pending, ready};
use core::{error::Error, time::Duration};
use std::os::fd::{AsFd, OwnedFd};
use std::{env, ffi::OsStr, io, os::unix::net::UnixStream, process::Stdio, thread};

use rstest::rstest;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, getpgid, getpid, kill_process, test_kill_process};
use rustix::termios::Winsize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, sink};
use tokio::process::{Child, Command};
use tokio::signal::unix::{self, SignalKind};
use tokio::{net::unix::pipe, task::yield_now, time::timeout};
use zirbana_terminal::process::{ExitStatus, Group, run};
use zirbana_terminal::{pty::Pty, standard_streams::Reader};

use super::{DEADLINE, held_group};

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(1);
const REPORT_TERM: &str = "echo $$ >&9; exit";

#[derive(Debug, Clone, Copy)]
enum Launch {
    Foreground,
    Capture,
}

impl Launch {
    async fn start<Reason>(self, program: impl AsRef<OsStr>, configure: impl FnOnce(&mut Command), grace: Duration, stopped: impl Future<Output = Reason>) -> io::Result<Result<ExitStatus, Reason>> {
        match self {
            Self::Foreground => run(program, configure, grace, stopped).await.map_err(|error| error.source),
            Self::Capture => Group::capture(program, configure, None, (sink(), sink()), grace, stopped).await,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stopped,
    Dropped(Launch),
    Killed(Launch),
}

#[derive(Debug, Clone, Copy)]
enum Cancellation {
    Stop,
    Drop,
}

fn caller() -> io::Result<Option<Command>> {
    let current = thread::current();
    let case = current.name().ok_or_else(|| io::Error::other("the test must run on its named thread"))?;
    let launch = || {
        let mut command = Command::new(env::current_exe()?);
        command.args(["--exact", case, "--nocapture"]).env(case, "").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        Ok(command)
    };
    env::var_os(case).is_none().then(launch).transpose()
}

fn pid(child: &Child) -> io::Result<Pid> { child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("the caller already exited")) }

fn block(input: OwnedFd, ready: OwnedFd) -> impl FnOnce(&mut Command) {
    move |command| {
        #[expect(unsafe_code, reason = "only getpid, write and read inherited descriptors between fork and exec")]
        unsafe {
            command.pre_exec(move || {
                rustix::io::write(&ready, &getpid().as_raw_pid().to_be_bytes())?;
                rustix::io::retry_on_intr(|| rustix::io::read(&input, &mut [0_u8][..]))?;
                Ok(())
            });
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LAUNCH]

#[rstest]
#[case::foreground(Launch::Foreground)]
#[case::capture(Launch::Capture)]
#[tokio::test]
async fn an_existing_interruption_precedes_program_lookup_and_signal_registration(#[case] launch: Launch) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let folder = tempfile::TempDir::new()?;
        let missing = folder.path().join("missing");
        let reason = io::ErrorKind::ConnectionAborted;
        let outcome = launch.start(&missing, |_| {}, GRACE, ready(reason)).await?;
        assert_eq!(outcome, Err(reason), "interruption before starting {}", missing.display());
        drop(folder);
        kill_process(getpid(), Signal::TERM)?;
        return Ok(());
    };
    let status = timeout(DEADLINE, command.status()).await??;
    assert_eq!(ExitStatus::from(status), ExitStatus::Signalled(Signal::TERM.as_raw()), "the caller retained its TERM disposition");
    Ok(())
}

#[rstest]
#[case::foreground(Launch::Foreground)]
#[case::capture(Launch::Capture)]
#[tokio::test]
async fn a_missing_program_fails_before_the_watchdog_grace_expires(#[case] launch: Launch) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let missing = folder.path().join("missing");
    let failed = timeout(DEADLINE, launch.start(&missing, |_| {}, DEADLINE * 2, pending::<()>())).await?;
    assert_eq!(failed.map_err(|error| error.kind()), Err(io::ErrorKind::NotFound), "{}", missing.display());
    Ok(())
}

#[rstest]
#[case::stop(Cancellation::Stop)]
#[case::drop(Cancellation::Drop)]
#[tokio::test]
async fn cancellation_reaps_a_child_blocked_before_exec(#[case] cancellation: Cancellation, #[values(Launch::Foreground, Launch::Capture)] launch: Launch) -> Result<(), Box<dyn Error>> {
    let (child, caller) = UnixStream::pair()?;
    child.set_read_timeout(Some(DEADLINE * 2))?;
    caller.set_nonblocking(true)?;
    let mut caller = tokio::net::UnixStream::from_std(caller)?;
    let configure = block(child.as_fd().try_clone_to_owned()?, child.into());
    let reaped = async {
        let grace = DEADLINE * 2;
        let pid = match cancellation {
            Cancellation::Stop => launch.start("cat", configure, grace, caller.read_i32()).await?.err().ok_or("launch ignored the interruption")??,
            Cancellation::Drop => tokio::select! {
                pid = caller.read_i32() => pid?,
                result = launch.start("cat", configure, grace, pending::<()>()) => return Err(format!("launch ended before drop: {:?}", result?).into()),
            },
        };
        let pid = Pid::from_raw(pid).ok_or("missing child PID")?;
        loop {
            match test_kill_process(pid) {
                Ok(()) => yield_now().await,
                Err(error) => break Ok::<_, Box<dyn Error>>((pid, error)),
            }
        }
    };
    let (pid, error) = timeout(DEADLINE, reaped).await??;
    assert_eq!(error, Errno::SRCH, "child {pid} after {cancellation:?} of {launch:?}");
    Ok(())
}

#[rstest]
#[case::foreground(Launch::Foreground)]
#[case::capture(Launch::Capture)]
#[tokio::test]
async fn a_command_ends_when_its_caller_dies_before_exec(#[case] launch: Launch) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let input = io::stdin().as_fd().try_clone_to_owned()?;
        let ready = io::stderr().as_fd().try_clone_to_owned()?;
        return Err(format!("caller survived launch: {:?}", launch.start("cat", block(input, ready), GRACE, pending::<()>()).await?).into());
    };
    let mut caller = command.stdin(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let input = caller.stdin.take().ok_or("missing command input")?;
    let mut held = caller.stderr.take().ok_or("missing command diagnostics")?;
    let child = timeout(DEADLINE, held.read_i32()).await??;
    caller.kill().await?;
    assert_eq!(timeout(DEADLINE, held.read(&mut [0])).await??, 0, "the blocked child {child} kept stderr open");
    drop(input);
    Ok(())
}

// --- [REDIRECTION]

#[tokio::test]
async fn piped_output_preserves_the_foreground_exit_while_a_descendant_holds_both_streams() -> Result<(), Box<dyn Error>> {
    let (input, release) = UnixStream::pair()?;
    release.set_nonblocking(true)?;
    let mut release = tokio::net::UnixStream::from_std(release)?;
    let script = r#"
        emit() { dd if=/dev/zero bs=65536 count=32; }
        emit && emit >&2 || exit 1
        exec 3<&0
        read -r reply <&3 &
        exit "$0""#;
    let code = 37;
    let configure = |command: &mut Command| {
        command.args(["-c", script]).arg(code.to_string()).stdin(OwnedFd::from(input)).stdout(Stdio::piped()).stderr(Stdio::piped());
    };
    let status = timeout(DEADLINE, run("sh", configure, GRACE, pending::<()>())).await??;
    assert_eq!(status, Ok(ExitStatus::Exited(code)), "foreground status after writing to both pipes");
    release.write_u8(b'\n').await?;
    assert_eq!(timeout(DEADLINE, release.read(&mut [0])).await??, 0, "descendant exited after release");
    Ok(())
}

#[tokio::test]
async fn a_command_can_close_its_output_before_its_input_ends() -> Result<(), Box<dyn Error>> {
    let (input, response) = io::pipe()?;
    let (output, writer) = io::pipe()?;
    let redirect = |command: &mut Command| {
        command.args(["-c", "exec >&-; read -r reply"]).stdin(input).stdout(writer);
    };
    let respond = async move {
        let mut output = pipe::Receiver::from_owned_fd(output.into())?;
        let mut response = pipe::Sender::from_owned_fd(response.into())?;
        let closed = output.read(&mut [0]).await?;
        response.write_u8(b'\n').await?;
        Ok::<_, io::Error>(closed)
    };
    let (status, closed) = timeout(DEADLINE, async { tokio::join!(run("sh", redirect, GRACE, pending::<()>()), respond) }).await?;
    assert_eq!((status?, closed?), (Ok(ExitStatus::Exited(0)), 0), "the caller saw EOF before answering the command");
    Ok(())
}

// --- [SIGNALS]

#[rstest]
#[case::terminate(Signal::TERM, ExitStatus::Signalled(Signal::KILL.as_raw()))]
#[case::hang_up(Signal::HUP, ExitStatus::Exited(3))]
#[case::interrupt(Signal::INT, ExitStatus::Exited(3))]
#[case::quit(Signal::QUIT, ExitStatus::Exited(3))]
#[tokio::test]
async fn a_command_gets_the_terminal_of_its_caller_and_its_signals(#[case] signal: Signal, #[case] status: ExitStatus) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let terminal = io::stderr().as_fd().try_clone_to_owned()?;
        let configure = |command: &mut Command| {
            command.args(["-c", r#"trap 'exit 3' "$0"; trap 'kill -KILL $$' TERM; stty size <&1; echo $$ >&2; read -r reply"#]).arg(signal.as_raw().to_string()).stdout(terminal);
        };
        assert_eq!(run("sh", configure, GRACE, pending::<()>()).await?, Ok(status), "status after {signal:?}");
        return Ok(());
    };
    let (pty, peer) = Pty::open()?;
    let window = Winsize { ws_row: 31, ws_col: 97, ws_xpixel: 0, ws_ypixel: 0 };
    pty.resize(window)?;
    let mut shown = BufReader::new(Reader::from_fd(pty.as_fd())?).lines();
    let mut child = command.process_group(0).stdin(Stdio::piped()).stderr(peer).spawn()?;
    drop(command);
    let input = child.stdin.take().ok_or("missing command input")?;
    let size = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing terminal size")?;
    let leader = timeout(DEADLINE, shown.next_line()).await??.ok_or("missing command PID")?;
    let caller = pid(&child)?;
    let leader = Pid::from_raw(leader.parse()?).ok_or("the command runs")?;
    assert_eq!(getpgid(Some(leader))?, caller, "the command shares the caller's process group");
    assert_eq!(size.split_whitespace().map(str::parse).collect::<Result<Vec<u16>, _>>()?, [window.ws_row, window.ws_col], "window after redirect");
    kill_process(caller, signal)?;
    timeout(DEADLINE, child.wait()).await??.exit_ok()?;
    drop(input);
    Ok(())
}

// --- [DESCENDANTS]

#[rstest]
#[case::it_is_stopped(Ending::Stopped, None)]
#[case::run_is_dropped(Ending::Dropped(Launch::Foreground), None)]
#[case::capture_is_dropped(Ending::Dropped(Launch::Capture), None)]
#[case::the_caller_of_run_is_killed(Ending::Killed(Launch::Foreground), Some(REPORT_TERM))]
#[case::the_caller_of_run_is_killed_and_it_ignores_term(Ending::Killed(Launch::Foreground), None)]
#[case::the_caller_of_capture_is_killed(Ending::Killed(Launch::Capture), Some(REPORT_TERM))]
#[case::the_caller_of_capture_is_killed_and_it_ignores_term(Ending::Killed(Launch::Capture), None)]
#[tokio::test]
async fn a_command_ends_with_every_process_it_started_when(#[case] ending: Ending, #[case] trap: Option<&str>) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let configure = |command: &mut Command| {
            let script = r#"
                test ! -e /proc/self/comm || printf 'job\n) S 1' >/proc/self/comm || exit
                exec 9>held
                trap "$0" TERM
                (cat <idle >&9 &)
                (echo $$; exec cat) <idle >&9 &
                wait"#;
            command.args(["-c", script, trap.unwrap_or_default()]);
        };
        let mut stop = unix::signal(SignalKind::user_defined1())?;
        match ending {
            Ending::Stopped => assert_eq!(run("sh", configure, GRACE, stop.recv()).await?, Err(Some(())), "stopping the command"),
            Ending::Dropped(launch) => tokio::select! {
                Some(()) = stop.recv() => (),
                result = launch.start("sh", configure, GRACE, pending::<()>()) => return Err(format!("command ended before drop: {:?}", result?).into()),
            },
            Ending::Killed(launch) => return Err(format!("caller survived launch: {:?}", launch.start("sh", configure, GRACE, pending::<()>()).await?).into()),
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
        Ending::Stopped | Ending::Dropped(_) => {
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
