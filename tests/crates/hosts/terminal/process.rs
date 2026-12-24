use core::error::Error;
use core::future::pending;
use core::time::Duration;

use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_terminal::process::{ExitStatus, Group};
use zirbana_terminal::pty::Pty;

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_millis(200);

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::leader_ignoring_the_signal("trap '' TERM; sleep 60 & echo $!; wait; sleep 60", 9)]
#[case::descendant_ignoring_the_signal("(trap '' TERM; exec sleep 60) & echo $!; wait", 15)]
#[tokio::test]
async fn an_interrupted_group_ends_with_every_process_it_started(#[case] script: &str, #[case] signal: i32) -> Result<(), Box<dyn Error>> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let interrupted = async {
        sleep(GRACE).await;
        "cancelled"
    };
    let mut command = shell(script);
    let output = Group::capture(&mut command, None, (&mut stdout, &mut stderr), GRACE, interrupted).await?;
    assert_eq!((output.interruption, output.status), (Some("cancelled"), Some(ExitStatus::Signalled(signal))));
    let child = Pid::from_raw(str::from_utf8(&stdout)?.trim_ascii().parse()?).ok_or("the shell printed its child")?;
    let ended = async {
        while test_kill_process(child) != Err(Errno::SRCH) {
            sleep(Duration::from_millis(10)).await;
        }
    };
    Ok(timeout(Duration::from_secs(5), ended).await?)
}

#[tokio::test]
async fn a_command_takes_its_input_and_ends_while_a_descendant_holds_its_output() -> Result<(), Box<dyn Error>> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut command = shell("cat; echo failed >&2; sleep 5 & exit 7");
    let run = Group::capture(&mut command, Some(b"input\0\n"), (&mut stdout, &mut stderr), GRACE, pending::<()>());
    let output = timeout(Duration::from_secs(4), run).await??;
    assert_eq!((output.status, stdout.as_slice(), stderr.as_slice()), (Some(ExitStatus::Exited(7)), b"input\0\n".as_slice(), b"failed\n".as_slice()));
    assert!(output.stdout_error.is_some(), "the output the descendant still holds is reported as open");
    Ok(())
}

#[tokio::test]
async fn a_pseudoterminal_returns_what_was_queued_when_its_command_exits() -> Result<(), Box<dyn Error>> {
    let (pty, peer) = Pty::open(None)?;
    let mut child = shell("test -t 1 && seq 1 2000").stdout(peer).kill_on_drop(true).spawn()?;
    let mut output = Vec::new();
    let exited = async { drop(child.wait().await) };
    timeout(Duration::from_secs(10), pty.relay(&mut output, exited)).await??;
    let lines = str::from_utf8(&output)?.lines().collect::<Vec<_>>();
    assert_eq!((lines.len(), lines.last().copied()), (2000, Some("2000")));
    Ok(())
}
