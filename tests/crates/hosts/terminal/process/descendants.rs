use core::{error::Error, future::pending, time::Duration};
use std::{io, os::fd::OwnedFd, process::Stdio};

use rstest::rstest;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::process::{Pid, test_kill_process};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, empty, sink};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{ExitStatus, Process, run};

use super::{DEADLINE, caller, shell};

// --- [FIXTURES] ------------------------------------------------------------------------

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

fn program(script: &str, trap: Option<&str>) -> Command {
    let mut command = shell(script);
    command.arg(trap.unwrap_or_default());
    command
}

fn discarding() -> Console<'static> { Console::new(sink(), sink()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::it_is_stopped(Ending::Stopped, false, DAEMON_AND_CHILD, Some(REPORT_TERM))]
#[case::it_is_stopped_and_ignores_term(Ending::Stopped, false, DAEMON_AND_CHILD, None)]
#[case::it_is_stopped_while_it_forks(Ending::Stopped, true, FORKS, None)]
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
#[tokio::test]
async fn a_command_ends_with_every_process_it_started_once_its_caller_is_killed(
    #[values(false, true)] is_captured: bool,
    #[values(Some(REPORT_TERM), None)] trap: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let ended = run(program(DAEMON_AND_CHILD, trap), is_captured.then(discarding), GRACE, pending::<()>()).await?;
        return Err(format!("the command ended by itself: {ended:?}").into());
    };
    let mut held = Held::new()?;
    let mut child = command.current_dir(&held.folder).spawn()?;
    let leader = held.event().await?.ok_or("the command did not start")?;
    child.kill().await?;
    assert_eq!([held.event().await?, held.event().await?], [trap.map(|_| leader), None], "TERM handler before the last process ended");
    Ok(())
}

#[tokio::test]
async fn a_process_ends_with_its_group_once_its_caller_is_killed() -> Result<(), Box<dyn Error>> {
    let Some(mut command) = caller()? else {
        let ended = Process::<io::Error>::spawn(shell("exec 9>held; echo up >&9; cat <idle & wait"))?.success(empty()).await;
        return Err(format!("the process ended by itself: {ended:?}").into());
    };
    let mut held = Held::new()?;
    let mut child = command.current_dir(&held.folder).spawn()?;
    assert_eq!(held.event().await?.as_deref(), Some("up"));
    child.kill().await?;
    assert_eq!(held.event().await?, None, "a process still holds what it opened");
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
