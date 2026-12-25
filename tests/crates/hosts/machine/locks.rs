use core::error::Error;
use core::iter::{chain, repeat_with};
use core::time::Duration;
use std::ffi::OsString;

use futures::future::join_all;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_worker_at_a_time_holds_a_lock_that_another_program_takes_too() -> Result<(), Box<dyn Error>> {
    const ADD: &str = r#"read -r held <"$1"; sleep 0.02; echo "$((held + 1))" >"$1""#;
    let (machine, folder) = (Machine::Local, TempDir::new()?);
    let (lock, count) = (folder.path().join("lock"), folder.path().join("count"));
    fs_err::write(&count, "0\n")?;
    let add = shell(ADD, [&count]);
    let program = cfg_select! {
        target_os = "macos" => ["lockf", "-k"],
        _ => ["flock", "--"],
    };
    let guarded = chain(program.map(OsString::from), chain([lock.clone().into()], add.clone())).collect::<Vec<_>>();
    let ours = repeat_with(|| machine.while_locked(&lock, Privilege::User, machine.exec(&add, &[], Privilege::User), |failure| failure)).take(4);
    let theirs = repeat_with(|| machine.exec(&guarded, &[], Privilege::User)).take(4);
    let (ours, theirs) = timeout(Duration::from_secs(20), async { tokio::join!(join_all(ours), join_all(theirs)) }).await?;
    chain(ours, theirs).try_for_each(|added| added.map(drop))?;
    assert_eq!(fs_err::read_to_string(&count)?, "8\n", "a worker read the count while another held it");
    Ok(())
}
