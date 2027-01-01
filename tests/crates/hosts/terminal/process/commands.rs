use core::fmt::Debug;
use core::future::{pending, ready};
use core::{error::Error, time::Duration};
use std::os::fd::{AsFd, OwnedFd};
use std::{io, process::Stdio};

use rstest::rstest;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::io::write;
use rustix::process::{Pid, Signal, getpgid, ioctl_tiocsctty, kill_process, setsid, test_kill_process};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines, empty, sink};
use tokio::net::unix::pipe;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana_faults::child_process;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{ExitStatus, Process, run};
use zirbana_terminal::standard_streams::Reader;

use super::{DEADLINE, shell};
use crate::{open_terminal, resize};

// --- [VALUES] --------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(1);

const REPORT_TERM: &str = "echo $$ >&9; exit";

const DAEMON_AND_CHILD: &str = r#"
    test ! -e /proc/self/comm || printf 'job\n) S 1' >/proc/self/comm || exit
    exec 9>held
    trap "$0" TERM
    ($(command -v setsid) cat <idle >&9 2>&- &)
    (echo $$; exec cat) <idle >&9 &
    wait"#;

const FORKS: &str = r#"
    exec 3<idle 9>held
    trap "$0" TERM
    echo $$ >&9
    while test -p idle; do read -r release <&3 & kill -KILL $!; wait; done"#;

#[cfg(target_os = "linux")]
const ENDED_FIRST_THREAD: &str = r#"
    exec 9>held
    cat <idle &
    exec python3 -c '
import ctypes, os, threading, time
def report():
    while open("/proc/self/stat").read().rsplit(")", 1)[1].split()[0] != "Z": time.sleep(0.01)
    os.write(9, b"started\n")
    time.sleep(3600)
threading.Thread(target=report).start()
ctypes.CDLL(None).syscall({"aarch64": 93, "x86_64": 60}[os.uname().machine], 0)'"#;

// --- [TYPES] ---------------------------------------------------------------------------

struct Held {
    folder: TempDir,
    _release: OwnedFd,
    events: Lines<BufReader<ChildStdout>>,
    _observer: Child,
}

impl Held {
    fn new() -> io::Result<Self> {
        let folder = TempDir::new()?;
        let [idle, held] = ["idle", "held"].map(|name| folder.path().join(name));
        [&idle, &held].into_iter().try_for_each(|path| mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR))?;
        let release = open(&idle, OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
        let mut observer = Command::new("cat").arg(held).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let events = BufReader::new(observer.stdout.take().ok_or(io::ErrorKind::NotConnected)?).lines();
        Ok(Self { folder, _release: release, events, _observer: observer })
    }

    async fn event(&mut self) -> io::Result<Option<String>> { timeout(DEADLINE, self.events.next_line()).await? }
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Stopped,
    StoppedAndDropped,
    Dropped,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn program(script: &str, trap: Option<&str>) -> Command {
    let mut command = shell(script);
    command.arg(trap.unwrap_or_default());
    command
}

fn discarding() -> Console<'static> { Console::new(sink(), sink()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DESCENDANTS]

#[rstest]
#[case::it_is_stopped(Ending::Stopped, false, DAEMON_AND_CHILD, Some(REPORT_TERM))]
#[case::it_is_stopped_and_ignores_term(Ending::Stopped, false, DAEMON_AND_CHILD, None)]
#[case::it_is_stopped_while_it_forks(Ending::Stopped, true, FORKS, None)]
#[cfg(target_os = "linux")]
#[case::it_is_stopped_after_its_first_thread_ended(Ending::Stopped, false, ENDED_FIRST_THREAD, None)]
#[case::it_is_stopped_and_run_is_dropped_before_the_grace_period_ends(Ending::StoppedAndDropped, false, DAEMON_AND_CHILD, None)]
#[case::run_is_dropped(Ending::Dropped, false, DAEMON_AND_CHILD, None)]
#[case::capture_is_dropped(Ending::Dropped, true, DAEMON_AND_CHILD, None)]
#[tokio::test]
async fn a_command_ends_with_every_process_it_started_when(#[case] ending: Ending, #[case] is_captured: bool, #[case] script: &str, #[case] trap: Option<&str>) -> Result<(), Box<dyn Error>> {
    const LONG: Duration = DEADLINE.saturating_mul(4);
    let mut held = Held::new()?;
    let (console, mut command) = (is_captured.then(discarding), program(script, trap));
    command.current_dir(&held.folder);
    let started = match ending {
        Ending::Stopped => timeout(DEADLINE, run(command, console, trap.map_or(GRACE, |_| LONG), held.event())).await??.err().ok_or("the command ended by itself")?,
        Ending::StoppedAndDropped => {
            let (reached, stopping) = oneshot::channel();
            let stopped = async { reached.send(held.event().await) };
            tokio::select! {
                started = stopping => started?,
                ended = run(command, console, LONG, stopped) => return Err(format!("the command ended before the drop: {:?}", ended?).into()),
            }
        }
        Ending::Dropped => tokio::select! {
            started = held.event() => started,
            ended = run(command, console, LONG, pending::<()>()) => return Err(format!("the command ended before the drop: {:?}", ended?).into()),
        },
    };
    let leader = started?.ok_or("the command did not start")?;
    assert_eq!([held.event().await?, held.event().await?], [trap.map(|_| leader), None], "TERM handler before the last process ended, after {ending:?}");
    Ok(())
}

#[rstest]
#[case::a_command_that_reports_its_end(async || run(program(DAEMON_AND_CHILD, Some(REPORT_TERM)), None, GRACE, pending::<()>()).await, true)]
#[case::a_captured_command_that_ignores_term(async || run(program(DAEMON_AND_CHILD, None), Some(discarding()), GRACE, pending::<()>()).await, false)]
#[case::a_process_and_its_group(async || Process::<io::Error>::spawn(shell("exec 9>held; echo up >&9; cat <idle & wait"))?.success(empty()).await, false)]
#[tokio::test]
async fn a_killed_caller_leaves_nothing_running_of<Ended: Debug>(#[case] start: impl AsyncFnOnce() -> Ended, #[case] reports: bool) -> Result<(), Box<dyn Error>> {
    let mut command = child_process(async { Err::<(), _>(format!("the program ended by itself: {:?}", start().await)) }).await?;
    let mut held = Held::new()?;
    let mut child = command.current_dir(&held.folder).spawn()?;
    let leader = held.event().await?.ok_or("the program did not start")?;
    child.kill().await?;
    assert_eq!([held.event().await?, held.event().await?], [reports.then_some(leader), None], "TERM handler before the last process ended");
    Ok(())
}

#[tokio::test]
async fn a_command_that_ends_by_itself_leaves_its_descendants_running() -> Result<(), Box<dyn Error>> {
    let (held, input) = (Held::new()?, b"input\0\n");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut command = shell(r#"exec 3<idle; cat; read -r release <&3 & echo "$!" >&2; exit 7"#);
    command.current_dir(&held.folder);
    let capture = run(command, Some(Console::new(&mut stdout, &mut stderr).with_input(input.as_slice())), GRACE, pending::<()>());
    let output = timeout(DEADLINE, capture).await??;
    assert_eq!((output, stdout.as_slice()), (Ok(ExitStatus::Exited(7)), input.as_slice()), "output queued before the command exited, whose pipes a descendant holds");
    let descendant = Pid::from_raw(str::from_utf8(&stderr)?.trim_end().parse()?).ok_or("missing descendant")?;
    assert_eq!(test_kill_process(descendant), Ok(()), "a stop alone ends what a command leaves behind");
    Ok(())
}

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
#[case::terminate(Signal::TERM, false, "kill -KILL $$", ExitStatus::Signalled(Signal::KILL.as_raw()))]
#[case::hang_up(Signal::HUP, false, "exit 3", ExitStatus::Exited(3))]
#[case::interrupt(Signal::INT, false, "exit 3", ExitStatus::Exited(3))]
#[case::interrupt_typed_at_the_terminal(Signal::INT, true, "exit 3", ExitStatus::Exited(3))]
#[tokio::test]
async fn a_command_gets_the_terminal_of_its_caller_and_each_signal_once(
    #[case] signal: Signal,
    #[case] is_typed: bool,
    #[case] ending: &str,
    #[case] status: ExitStatus,
) -> Result<(), Box<dyn Error>> {
    const COUNTING: &str = r#"
        count=0
        trap 'count=$((count + 1))' "$0"
        stty size <&1
        echo $$
        while test $count -eq 0; do sleep 0.01; done
        sleep 0.3
        echo $count
        eval "$1""#;
    let calling = async {
        setsid()?;
        is_typed.then(|| ioctl_tiocsctty(io::stderr())).transpose()?;
        let mut program = shell(COUNTING);
        program.args([signal.as_raw().to_string().as_str(), ending]).stdout(io::stderr().as_fd().try_clone_to_owned()?);
        assert_eq!(run(program, None, GRACE, pending::<()>()).await?, Ok(status), "status after {signal:?}");
        Ok::<_, Box<dyn Error>>(())
    };
    let mut command = child_process(calling).await?;
    let (controller, peer) = open_terminal()?;
    resize(&controller, 31, 97)?;
    let mut shown = BufReader::new(Reader::from_fd(controller.as_fd())?).lines();
    let mut child = command.stderr(peer).spawn()?;
    drop(command);
    let mut line = async || Ok::<_, Box<dyn Error>>(timeout(DEADLINE, shown.next_line()).await??.ok_or("the command ended too early")?);
    let (size, leader) = (line().await?, Pid::from_raw(line().await?.parse()?).ok_or("the command runs")?);
    let caller = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the caller already exited")?;
    assert_eq!((size.as_str(), getpgid(Some(leader))?), ("31 97", caller), "the window and the process group of the caller");
    let sent = if is_typed { write(&controller, b"\x03").map(drop) } else { kill_process(caller, signal) };
    sent?;
    assert_eq!(line().await?.trim_start_matches("^C"), "1", "how often the command received {signal:?}");
    timeout(DEADLINE, child.wait()).await??.exit_ok()?;
    Ok(())
}
