use core::error::Error;
use core::time::Duration;
use std::process::Command;

use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::child_of_a_shell("sleep 60 & echo; wait")]
#[case::deaf_to_a_polite_signal("trap '' TERM HUP INT; echo; sleep 60; sleep 60")]
#[tokio::test]
async fn a_dropped_command_ends_with_every_process_it_started(#[case] script: &str) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let path = folder.path().join("held");
    Command::new("mkfifo").arg(&path).status()?;
    let (mut held, own) = (pipe::OpenOptions::new().open_receiver(&path)?, pipe::OpenOptions::new().open_sender(&path)?);
    let command = shell(&format!("exec 9>\"$1\"; {{ {script}; }} | tee /dev/fd/9"), [path]);
    tokio::select! {
        ended = Machine::Local.run(&command, &[], Privilege::User) => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = held.read_u8() => assert_eq!(started?, b'\n'),
    }
    drop(own);
    assert_eq!(timeout(Duration::from_secs(5), held.read_to_end(&mut Vec::new())).await??, 0, "a process still holds what it opened");
    Ok(())
}
