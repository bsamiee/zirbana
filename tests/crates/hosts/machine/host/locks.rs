use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::iter::{chain, repeat_with};
use core::time::Duration;
use std::ffi::OsString;
use std::path::Path;

use futures::future::join_all;
use tokio::sync::oneshot;
use tokio::time::timeout;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

const LOCK: &str = "locks/host";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_worker_at_a_time_holds_a_lock_across_connections_users_and_programs() -> Result<(), Box<dyn Error>> {
    const ADD: &str = r#"read -r held <count; sleep 0.1; echo "$((held + 1))" >count"#;
    let (container, client) = Container::start().await?;
    let (first, second) = (Machine::from(client), Machine::from(container.connect().await?));
    let start = first.exec(shell("echo 0 >count", [""; 0]), &[], Privilege::User);
    first.while_locked(Path::new(LOCK), Privilege::User, start, |failure| failure).await?;
    let add = shell(ADD, [""; 0]);
    let callers = [(&first, Privilege::User), (&first, Privilege::Root), (&second, Privilege::User), (&second, Privilege::Root)];
    let ours = callers.map(|(machine, privilege)| machine.while_locked(Path::new(LOCK), privilege, machine.exec(&add, &[], Privilege::User), |failure| failure));
    let guarded = chain(["flock", "--", LOCK].map(OsString::from), add.clone()).collect::<Vec<_>>();
    let theirs = repeat_with(|| first.exec(&guarded, &[], Privilege::User)).take(4);
    let (ours, theirs) = timeout(DEADLINE, async { tokio::join!(join_all(ours), join_all(theirs)) }).await?;
    chain(ours, theirs).try_for_each(|added| added.map(drop))?;
    assert_eq!(first.exec(["cat", "count"], &[], Privilege::User).await?, b"8\n", "a worker read the count while another held it");
    Ok(())
}

#[tokio::test]
async fn a_lock_returns_when_its_connection_or_its_caller_goes_and_no_work_runs_without_it() -> Result<(), Box<dyn Error>> {
    const SEVER: &str = r#"
        holder=$(grep -lx flock /proc/[0-9]*/comm)
        kill -KILL "$(sed -n 's/^PPid:[[:space:]]*//p' "${holder%comm}status")""#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let next = async || machine.while_locked(Path::new(LOCK), Privilege::User, async { Ok(()) }, |failure| failure).await;
    let work = async {
        let severed = async {
            machine.exec(shell(SEVER, [""; 0]), &[], Privilege::Root).await?;
            pending::<Result<(), MachineError>>().await
        };
        let lost = machine.while_locked(Path::new(LOCK), Privilege::User, severed, |failure| failure).await;
        assert_matches!(lost, Err(failure) if failure.is_connection_lost());
        next().await?;

        let (entered, held) = oneshot::channel();
        let endless = async {
            drop(entered.send(()));
            pending::<Result<(), MachineError>>().await
        };
        tokio::select! {
            ended = machine.while_locked(Path::new(LOCK), Privilege::User, endless, |failure| failure) => return Err(format!("the work ended by itself: {ended:?}").into()),
            started = held => started?,
        }
        next().await?;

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
    timeout(DEADLINE, work).await?
}
