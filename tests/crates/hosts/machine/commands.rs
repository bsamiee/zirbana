use core::error::Error;
use core::time::Duration;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, io};

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_machine::commands::{detached, shell};
use zirbana_machine::files::Content;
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

#[tokio::test]
async fn a_dropped_command_ends_with_every_process_it_started() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (path, mut open, own) = fifo(folder.path(), "open")?;
    let command = shell(r#"exec 9>"$1"; { sleep 60 & echo; wait; } | tee /dev/fd/9"#).args([path]);
    tokio::select! {
        ended = Machine::LOCAL.run(&command) => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = open.read_u8() => assert_eq!(started?, b'\n'),
    }
    drop(own);
    let open = File::from(open.into_blocking_fd()?);
    let ended = spawn_blocking(move || io::read_to_string(open));
    assert_eq!(timeout(DEADLINE, ended).await???, "", "a process still holds what it opened");
    Ok(())
}

#[tokio::test]
async fn a_finished_command_leaves_running_what_it_started() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let ((answers, mut answer, _writer), (requests, _reader, mut request)) = (fifo(folder.path(), "answers")?, fifo(folder.path(), "requests")?);
    let daemon = r#"{ read -r line; echo "$line"; } <"$1" >"$2" 2>/dev/null & echo started"#;
    assert_eq!(Machine::LOCAL.exec(shell(daemon).args([requests, answers])).await?, b"started\n");
    request.write_all(b"serving\n").await?;
    let mut served = [0; 8];
    timeout(DEADLINE, answer.read_exact(&mut served)).await??;
    assert_eq!(&served, b"serving\n");
    Ok(())
}

#[tokio::test]
async fn a_stream_of_a_command_ends_with_the_kind_its_machine_gives_the_failure() -> Result<(), Box<dyn Error>> {
    let refused = Machine::LOCAL.open(shell("echo 'sudo: a password is required' >&2; exit 1")).await?.read_to_end(&mut Vec::new()).await;
    assert_eq!(refused.map_err(|failure| failure.kind()), Err(io::ErrorKind::PermissionDenied));
    Ok(())
}

#[tokio::test]
async fn a_detached_script_ends_its_work_after_its_caller_has_left() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (path, mut steps, _writer) = fifo(folder.path(), "steps")?;
    let script = detached(r#"echo >"$1"; read -r _; echo "$2" >"$1""#).args([path.as_os_str(), "it's whole".as_ref()]);
    let process = Machine::LOCAL.open(&script).await?;
    assert_eq!(timeout(DEADLINE, steps.read_u8()).await??, b'\n');
    drop(process);
    let mut left = [0; 11];
    timeout(DEADLINE, steps.read_exact(&mut left)).await??;
    assert_eq!(&left, b"it's whole\n");
    let output = Machine::LOCAL.run(detached("echo out; echo err >&2; exit 3")).await?;
    assert_eq!((output.status, output.stdout, output.stderr), (ExitStatus::Exited(3), b"out\n".to_vec(), b"err\n".to_vec()), "a caller that stays gets the whole answer");
    Ok(())
}

#[tokio::test]
async fn commands_of_a_batch_run_at_once_and_keep_what_each_printed() -> Result<(), Box<dyn Error>> {
    const FAILS: &str = "head -c 200000 /dev/zero; echo refused >&2; exit 3";
    let folder = TempDir::new()?;
    let (path, _receiver, _sender) = fifo(folder.path(), "met")?;
    let [waits_for_the_last, meets] = [format!("read -r line <'{0}'; echo \"$line here\"", path.display()), format!("echo met >'{}'", path.display())];
    let running = Machine::LOCAL.batch([&waits_for_the_last, FAILS, &meets]);
    let printed = timeout(DEADLINE, running).await??.map(|output| (output.status, output.stdout, output.stderr));
    let [met, failed, sent] = [(0, b"met here\n".to_vec(), Vec::new()), (3, vec![0; 200_000], b"refused".to_vec()), (0, Vec::new(), Vec::new())];
    assert_eq!(printed, [met, failed, sent].map(|(status, stdout, stderr)| (ExitStatus::Exited(status), stdout, stderr)));
    Ok(())
}

#[tokio::test]
async fn a_program_is_the_first_file_of_its_name_that_runs() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [first, second] = ["first", "second"].map(|name| folder.path().join(name));
    let program = |mode| Content::file("#!/bin/sh\n", mode);
    let earlier = [("folder/program", program(0o755)), ("closed", program(0o644)), ("twice", program(0o755))].map(|(name, content)| (first.join(name), content));
    let later = ["folder", "closed", "twice"].map(|name| (second.join(name), program(0o755)));
    Machine::LOCAL.place(earlier.into_iter().chain(later)).await?;
    let programs = Machine::LOCAL.find_programs(&env::join_paths([&first, &second])?, ["absent", "closed", "folder", "twice"]).await?;
    let want = [("closed", &second), ("folder", &second), ("twice", &first)].map(|(name, folder)| (name.to_owned(), folder.join(name)));
    assert_eq!(programs, want.into());
    Ok(())
}
