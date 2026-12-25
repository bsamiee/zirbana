use core::error::Error;
use core::mem::DropGuard;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use futures::StreamExt;
use rstest::rstest;
use rustix::process::getuid;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::time::timeout;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
enum Caller {
    Output,
    Lines,
}

fn fifo(folder: &Path, name: &str) -> Result<(OsString, pipe::Receiver, pipe::Sender), Box<dyn Error>> {
    let path = folder.join(name);
    Command::new("mkfifo").arg(&path).status()?;
    let (receiver, sender) = (pipe::OpenOptions::new().open_receiver(&path)?, pipe::OpenOptions::new().open_sender(&path)?);
    Ok((path.into(), receiver, sender))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::child_of_a_shell("sleep 60 & echo; wait")]
#[case::pipeline("{ echo; exec sleep 60; } | cat")]
#[case::deaf_to_a_polite_signal("trap '' TERM HUP INT; echo; sleep 60; sleep 60")]
#[tokio::test]
async fn a_dropped_command_ends_with_every_process_it_started(#[case] script: &str, #[values(Caller::Output, Caller::Lines)] caller: Caller) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (path, mut held, own) = fifo(folder.path(), "held")?;
    let command = shell(&format!("exec 9>\"$1\"; {{ {script}; }} | tee /dev/fd/9"), [path]);
    let running = async {
        match caller {
            Caller::Output => drop(Machine::Local.run(&command, &[], Privilege::User).await?),
            Caller::Lines => Machine::Local.lines(&command, Privilege::User).await?.for_each(async |_| ()).await,
        }
        Ok::<_, MachineError>(())
    };
    tokio::select! {
        ended = running => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = held.read_u8() => assert_eq!(started?, b'\n'),
    }
    drop(own);
    assert_eq!(timeout(DEADLINE, held.read_to_end(&mut Vec::new())).await??, 0, "a process still holds what it opened");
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
    assert_eq!(printed, [(ExitStatus::Exited(0), b"met here\n".to_vec(), Vec::new()), (ExitStatus::Exited(3), vec![0; 200_000], b"refused".to_vec()), (ExitStatus::Exited(0), Vec::new(), Vec::new())]);
    Ok(())
}

#[tokio::test]
async fn program_discovery_uses_the_first_runnable_file_for_each_scope() -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let at = |path: &str| root.path().join(path);
    let folders = ["locked", "nested", "plain", "others", "bin with spaces"];
    folders.iter().try_for_each(|folder| fs_err::create_dir(at(folder)))?;
    fs_err::create_dir(at("nested/syncd"))?;
    [("locked/syncd", 0o755), ("plain/syncd", 0o644), ("others/syncd", 0o011), ("bin with spaces/syncd", 0o700)].into_iter().try_for_each(|(file, mode)| {
        let file = at(file);
        fs_err::write(&file, "#!/bin/sh\n")?;
        fs_err::set_permissions(&file, Permissions::from_mode(mode))
    })?;
    let path = std::env::join_paths(folders.map(at))?;
    let locked = at("locked");
    let restore = fs_err::metadata(&locked)?.permissions();
    fs_err::set_permissions(&locked, Permissions::from_mode(0o000))?;
    let cleanup = DropGuard::new(&locked, move |folder| drop(fs_err::set_permissions(folder, restore)));
    let search = async |privilege| Machine::Local.find_programs(&path, ["syncd", "netd"], privilege).await;
    let searched = [search(Privilege::User).await?, search(Privilege::Root).await?];
    drop(cleanup);
    let [user, system] = if getuid().is_root() { [at("locked/syncd"), at("locked/syncd")] } else { [at("bin with spaces/syncd"), at("others/syncd")] };
    assert_eq!(searched, [user, system].map(|program| BTreeMap::from([("syncd".to_owned(), program)])));
    Ok(())
}
