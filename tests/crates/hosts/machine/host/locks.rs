use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::iter::{self, repeat_with};
use core::{num::NonZero, time::Duration};
use std::path::Path;
use std::sync::mpsc;

use futures::future::join_all;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::sync::{Notify, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError, ShellSession};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_worker_at_a_time_holds_a_lock_across_connections_users_and_programs() -> Result<(), Box<dyn Error>> {
    const ADD: &str = r#"read -r count <"$1"; sleep 0.05; echo "$((count + 1))" >"$1""#;
    const GUARDED: &str = r#"case $(uname -s) in Darwin) exec lockf -k "$@";; *) exec flock -- "$@";; esac"#;
    let (container, client) = Container::start().await?;
    let (here, first, second, home) = (Machine::LOCAL, Machine::from(client), Machine::from(container.connect().await?), TempDir::new()?);
    let [first_root, second_root] = [&first, &second].map(Machine::root);
    let remote = [(&first, &first), (&first_root, &first), (&second, &second), (&second_root, &second)];
    for (folder, callers) in [(home.path(), [(&here, &here); 4]), (Path::new("/home/trial"), remote)] {
        let (lock, count, [(machine, _), ..]) = (folder.join("locks/host"), folder.join("count"), callers);
        machine.while_locked(&lock, machine.place([(count.as_path(), Content::file(b"0\n", 0o644))]), |failure| failure).await?;
        let add = shell(ADD).args([&count]);
        let ours = callers.map(|(holder, worker)| holder.while_locked(&lock, worker.exec(&add), |failure| failure));
        let guarded = shell(GUARDED).args(iter::once(lock.clone().into_os_string()).chain(add.clone()));
        let theirs = repeat_with(|| machine.exec(&guarded)).take(4);
        let (ours, theirs) = timeout(DEADLINE, Box::pin(async { tokio::join!(join_all(ours), join_all(theirs)) })).await?;
        ours.into_iter().chain(theirs).try_for_each(|added| added.map(drop))?;
        assert_eq!(machine.read(&count).await?.as_deref(), Some(b"8\n".as_slice()), "two held {} at once", lock.display());
    }
    Ok(())
}

#[tokio::test]
async fn a_lock_returns_when_its_connection_or_its_caller_goes_and_no_work_runs_without_it() -> Result<(), Box<dyn Error>> {
    const SEVER: &str = r#"
        for process in /proc/[0-9]*; do
            test "$process/fd/9" -ef "$1" || continue
            parent=$(sed -n 's/^PPid:[[:space:]]*//p' "$process/status")
            case $(cat "/proc/$parent/comm") in sshd*) kill -KILL "$parent";; esac
        done"#;
    let (_container, client) = Container::start().await?;
    let (machine, lock) = (Machine::from(client), Path::new("locks/host"));
    let severed = async {
        machine.root().exec(shell(SEVER).args(["/home/trial/locks/host"])).await?;
        pending::<Result<(), MachineError>>().await
    };
    let lost = timeout(DEADLINE, machine.while_locked(lock, severed, |failure| failure)).await?;
    assert_matches!(lost, Err(failure) if failure.is_connection_lost());

    let machine = machine.reconnect().await?;
    let entered = Notify::new();
    let endless = async {
        entered.notify_one();
        pending::<Result<(), MachineError>>().await
    };
    tokio::select! {
        ended = machine.while_locked(lock, endless, |failure| failure) => return Err(format!("the work ended: {ended:?}").into()),
        () = entered.notified() => (),
    }
    timeout(DEADLINE, machine.while_locked(lock, async { Ok(()) }, |failure| failure)).await??;

    let unheld = machine.while_locked(Path::new("/etc/hostname/lock"), async { Ok(()) }, |failure| failure).await;
    assert_matches!(unheld, Err(MachineError::Command { .. }), "the work ran without its lock");
    Ok(())
}

#[tokio::test]
async fn a_holder_that_falls_silent_loses_its_lock_and_learns_it() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let (machine, lock) = (Machine::from(client), Path::new("locks/host"));
    let config = ClientConfig { keepalive: Some(Duration::from_secs(1)), unanswered: NonZero::<u32>::MIN, ..container.options.clone() };
    let ((entered, holding), (resume, resumed)) = (oneshot::channel(), mpsc::channel::<()>());
    let silent = spawn_blocking(move || {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let holder = Machine::from(Client::open(config).await?);
            let computing = async {
                _ = entered.send(());
                _ = resumed.recv();
                Ok(())
            };
            holder.while_locked(lock, computing, |failure: MachineError| failure).await
        })
    });
    holding.await?;
    timeout(DEADLINE, machine.while_locked(lock, async { Ok(()) }, |failure: MachineError| failure)).await??;
    drop(resume);
    assert_matches!(silent.await?, Err(_), "it worked on without its lock and was not told");
    Ok(())
}

#[tokio::test]
async fn a_shell_runs_one_command_after_the_other_with_what_its_wrapper_opened_and_none_once_it_is_gone() -> Result<(), Box<dyn Error>> {
    const OPEN: &str = r#"exec 9<>"$1"; shift; exec "$@""#;
    const WRITE: &str = r#"printf %s "$1" >&9"#;
    const KILL: &str = r#"for process in /proc/[0-9]*; do test ! "$process/fd/9" -ef "$1" || kill -KILL "${process#/proc/}"; done"#;
    let (_container, client) = Container::start().await?;
    let (remote, home, file, large) = (Machine::from(client), TempDir::new()?, Path::new("/home/trial/opened"), "x".repeat(200_000));
    for (machine, file) in [(&Machine::LOCAL, home.path().join("opened")), (&remote, file.to_owned())] {
        let writing = async |session: ShellSession| {
            session.exec(shell(WRITE).args(["first"])).await?;
            let refused = session.exec(shell("echo reason >&2; exit 3")).await;
            session.exec(shell(WRITE).args([&large])).await?;
            Ok((refused, session.exec(shell(r#"cat -- "$1""#).args([&file])).await?))
        };
        let (refused, read) = timeout(DEADLINE, machine.with_shell(shell(OPEN).args([&file]), writing, |failure: MachineError| failure)).await??;
        assert_matches!(refused, Err(MachineError::Command { source, .. }) if (source.status, source.diagnostic.as_str()) == (ExitStatus::Exited(3), "reason"));
        assert_eq!(read, format!("first{large}").into_bytes(), "{}", file.display());
    }
    let late = async |session: ShellSession| {
        remote.root().exec(shell(KILL).args([file])).await?;
        session.exec(shell(WRITE).args(["late"])).await
    };
    let lost = timeout(DEADLINE, remote.with_shell(shell(OPEN).args([file]), late, |failure: MachineError| failure)).await?;
    assert_eq!((lost.is_err(), remote.read(file).await?), (true, Some(format!("first{large}").into_bytes())), "{lost:?}");
    Ok(())
}
