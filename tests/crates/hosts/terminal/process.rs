use core::error::Error;
use core::future::pending;
use core::time::Duration;
use std::io;

use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex, split};
use tokio::process::Command;
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::yield_now;
use tokio::time::timeout;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, ExitStatus, Group, Process};
use zirbana_terminal::pty::Pty;

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_millis(200);

pub(super) fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::that_ends_at_once("sleep 60 & echo; wait", 15)]
#[case::of_a_deaf_leader("trap '' TERM; sleep 60 & echo; wait; sleep 60", 9)]
#[case::of_a_deaf_descendant("(trap '' TERM; echo; exec sleep 60) & wait", 15)]
#[tokio::test]
async fn an_interrupted_group_ends_with_every_process_it_started(#[case] script: &str, #[case] signal: i32) -> Result<(), Box<dyn Error>> {
    let (mut started, stdout) = duplex(64);
    let output = Group::capture(&mut shell(script), None, (stdout, Vec::new()), GRACE, started.read_u8()).await?;
    let interruption = output.interruption.transpose()?;
    assert_eq!((interruption, output.status), (Some(b'\n'), Some(ExitStatus::Signalled(signal))));
    assert!(output.stdout_error.is_none() && output.stderr_error.is_none(), "a process still held the output: {:?} {:?}", output.stdout_error, output.stderr_error);
    Ok(())
}

#[tokio::test]
async fn a_command_takes_its_input_and_ends_while_a_descendant_holds_its_output() -> Result<(), Box<dyn Error>> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut command = shell("cat; echo failed >&2; sleep 60 & exit 7");
    let run = Group::capture(&mut command, Some(b"input\0\n"), (&mut stdout, &mut stderr), GRACE, pending::<()>());
    let output = timeout(Duration::from_secs(10), run).await??;
    assert_eq!((output.status, stdout.as_slice(), stderr.as_slice()), (Some(ExitStatus::Exited(7)), b"input\0\n".as_slice(), b"failed\n".as_slice()));
    assert!(output.stdout_error.is_some(), "the output the descendant still holds is reported as open");
    Ok(())
}

#[rstest]
#[case::reader_who_asked_for_it(true)]
#[case::reader_who_did_not(false)]
#[tokio::test]
async fn a_failed_command_ends_its_stream_in_failure_only_for_a(#[case] is_checked: bool) -> Result<(), Box<dyn Error>> {
    let mut command = shell("cat; echo diagnostic >&2; exit 37");
    let process = Process::spawn(&mut command, "compile".to_owned(), |failure| failure, io::Error::other)?;
    let mut process = if is_checked { process.fail_on_exit_status() } else { process };
    process.write_all(b"source\0\n").await?;
    process.shutdown().await?;
    let mut output = Vec::new();
    let ended = process.read_to_end(&mut output).await;
    assert_eq!((output.as_slice(), ended.is_err()), (b"source\0\n".as_slice(), is_checked));
    let want = CommandError { command: "compile".to_owned(), status: ExitStatus::Exited(37), stderr: "diagnostic".to_owned() };
    match ended {
        Err(failure) => assert_eq!(failure.downcast::<io::Error>()?.downcast::<CommandError>()?, want),
        Ok(_) => assert_eq!(process.output(tokio::io::empty()).await?.status, want.status),
    }
    Ok(())
}

#[tokio::test]
async fn a_reader_hears_a_program_that_answers_while_another_task_writes_to_it() -> Result<(), Box<dyn Error>> {
    let ((output, mut sink), (answers, mut answered)) = (duplex(64), unbounded_channel::<u8>());
    let ending = async move {
        while let Some(answer) = answered.recv().await {
            sink.write_u8(answer).await?;
        }
        Ok((ExitStatus::Exited(0), Capture::default()))
    };
    let (mut read, mut write) = split(Process::new("bridge".to_owned(), tokio::io::sink(), output, ending, io::Error::other));
    let reading = tokio::spawn(async move { read.read_u8().await });
    yield_now().await;
    write.write_all(b"question").await?;
    answers.send(b'!')?;
    assert_eq!(timeout(Duration::from_secs(5), reading).await???, b'!');
    Ok(())
}

#[tokio::test]
async fn a_pseudoterminal_returns_what_was_queued_when_its_command_exits() -> Result<(), Box<dyn Error>> {
    let (pty, peer) = Pty::open(None)?;
    let mut child = shell("test -t 1 && seq 1 2000").stdout(peer).kill_on_drop(true).spawn()?;
    let mut output = Vec::new();
    let exited = async { drop(child.wait().await) };
    timeout(Duration::from_secs(10), pty.relay(&mut output, exited)).await??;
    assert_eq!(str::from_utf8(&output)?.lines().map(str::parse).collect::<Result<Vec<u32>, _>>()?, (1..=2000).collect::<Vec<_>>());
    Ok(())
}
