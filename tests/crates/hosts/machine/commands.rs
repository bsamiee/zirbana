use core::error::Error;
use core::time::Duration;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(5);

fn fifo(folder: &Path, name: &str) -> Result<(PathBuf, pipe::Receiver, pipe::Sender), Box<dyn Error>> {
    let path = folder.join(name);
    Command::new("mkfifo").arg(&path).status()?;
    let (receiver, sender) = (pipe::OpenOptions::new().open_receiver(&path)?, pipe::OpenOptions::new().open_sender(&path)?);
    Ok((path, receiver, sender))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::child_of_a_shell("sleep 60 & echo; wait")]
#[case::deaf_to_a_polite_signal("trap '' TERM HUP INT; echo; sleep 60; sleep 60")]
#[tokio::test]
async fn a_dropped_command_ends_with_every_process_it_started(#[case] script: &str) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (path, mut held, own) = fifo(folder.path(), "held")?;
    let command = shell(&format!("exec 9>\"$1\"; {{ {script}; }} | tee /dev/fd/9"), [path]);
    tokio::select! {
        ended = Machine::Local.run(&command, &[], Privilege::User) => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = held.read_u8() => assert_eq!(started?, b'\n'),
    }
    drop(own);
    let mut held = File::from(held.into_blocking_fd()?);
    let ended = spawn_blocking(move || held.read_to_end(&mut Vec::new()));
    assert_eq!(timeout(DEADLINE, ended).await???, 0, "a process still holds what it opened");
    Ok(())
}

#[tokio::test]
async fn a_finished_command_leaves_running_what_it_started() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let ((answers, mut answer, _writer), (requests, _reader, mut request)) = (fifo(folder.path(), "answers")?, fifo(folder.path(), "requests")?);
    let daemon = r#"{ read -r line; echo "$line"; } <"$1" >"$2" 2>/dev/null & echo started"#;
    assert_eq!(Machine::Local.exec(shell(daemon, [requests, answers]), &[], Privilege::User).await?, b"started\n");
    request.write_all(b"serving\n").await?;
    let mut served = [0; 8];
    timeout(DEADLINE, answer.read_exact(&mut served)).await??;
    assert_eq!(&served, b"serving\n");
    Ok(())
}

#[tokio::test]
async fn commands_of_a_batch_run_at_once_and_keep_what_each_printed() -> Result<(), Box<dyn Error>> {
    const WAITS_FOR_THE_LAST: &str = r#"read -r line <"$1"; echo "$line $2""#;
    const FAILS: &str = "head -c 200000 /dev/zero; echo refused >&2; exit 3";
    let folder = TempDir::new()?;
    let (path, _receiver, _sender) = fifo(folder.path(), "met")?;
    let running = Machine::Local.batch([WAITS_FOR_THE_LAST, FAILS, r#"echo met >"$1""#], [path, "here".into()]);
    let printed = timeout(DEADLINE, running).await??.map(|output| (output.status, output.stdout, output.stderr));
    let [met, failed, sent] = [(0, b"met here\n".to_vec(), Vec::new()), (3, vec![0; 200_000], b"refused".to_vec()), (0, Vec::new(), Vec::new())];
    assert_eq!(printed, [met, failed, sent].map(|(status, stdout, stderr)| (ExitStatus::Exited(status), stdout, stderr)));
    Ok(())
}
