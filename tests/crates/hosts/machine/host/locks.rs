use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::iter::{self, repeat_with};
use core::time::Duration;
use std::path::Path;

use futures::future::join_all;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_worker_at_a_time_holds_a_lock_across_connections_users_and_programs() -> Result<(), Box<dyn Error>> {
    const ADD: &str = r#"read -r held <"$1"; sleep 0.05; echo "$((held + 1))" >"$1""#;
    const GUARDED: &str = r#"case $(uname -s) in Darwin) exec lockf -k "$@";; *) exec flock -- "$@";; esac"#;
    let (container, client) = Container::start().await?;
    let (here, first, second, home) = (Machine::Local, Machine::from(client), Machine::from(container.connect().await?), TempDir::new()?);
    let remote = [(&first, Privilege::User), (&first, Privilege::Root), (&second, Privilege::User), (&second, Privilege::Root)];
    for (folder, callers) in [(home.path(), [(&here, Privilege::User); 4]), (Path::new("/home/trial"), remote)] {
        let (lock, count, [(machine, _), ..]) = (folder.join("locks/host"), folder.join("count"), callers);
        machine.while_locked(&lock, Privilege::User, machine.write(&count, b"0\n", 0o644, Privilege::User), |failure| failure).await?;
        let add = shell(ADD, [&count]);
        let ours = callers.map(|(caller, privilege)| caller.while_locked(&lock, privilege, caller.exec(&add, &[], Privilege::User), |failure| failure));
        let guarded = shell(GUARDED, iter::once(lock.clone().into_os_string()).chain(add.clone()));
        let theirs = repeat_with(|| machine.exec(&guarded, &[], Privilege::User)).take(4);
        let (ours, theirs) = timeout(Duration::from_secs(30), Box::pin(async { tokio::join!(join_all(ours), join_all(theirs)) })).await?;
        ours.into_iter().chain(theirs).try_for_each(|added| added.map(drop))?;
        assert_eq!(machine.read(&count, Privilege::User).await?.as_deref(), Some(b"8\n".as_slice()), "a worker read the count while another held it, at {}", lock.display());
    }
    Ok(())
}

#[tokio::test]
async fn a_lock_returns_when_its_connection_or_its_caller_goes_and_no_work_runs_without_it() -> Result<(), Box<dyn Error>> {
    const SEVER: &str = r#"holder=$(grep -lx flock /proc/[0-9]*/comm); kill -KILL "$(sed -n 's/^PPid:[[:space:]]*//p' "${holder%comm}status")""#;
    let (_container, client) = Container::start().await?;
    let (machine, lock) = (Machine::from(client), Path::new("locks/host"));
    let work = async {
        let severed = async {
            machine.exec(shell(SEVER, [""; 0]), &[], Privilege::Root).await?;
            pending::<Result<(), MachineError>>().await
        };
        let lost = machine.while_locked(lock, Privilege::User, severed, |failure| failure).await;
        assert_matches!(lost, Err(failure) if failure.is_connection_lost());

        let (entered, held) = oneshot::channel();
        let endless = async {
            entered.send(()).unwrap_or_default();
            pending::<Result<(), MachineError>>().await
        };
        tokio::select! {
            ended = machine.while_locked(lock, Privilege::User, endless, |failure| failure) => return Err(format!("the work ended by itself: {ended:?}").into()),
            started = held => started?,
        }
        machine.while_locked(lock, Privilege::User, async { Ok(()) }, |failure| failure).await?;

        let mut is_started = false;
        let unlocked = async {
            is_started = true;
            Ok(())
        };
        let refused = machine.while_locked(Path::new("/etc/hostname/lock"), Privilege::User, unlocked, |failure| failure).await;
        assert_matches!(refused, Err(MachineError::Command { .. }));
        assert!(!is_started, "the work ran without its lock");
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(30), work).await?
}
