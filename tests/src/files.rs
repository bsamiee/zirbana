use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;

use nonempty_collections::nev;
use serde_json::Value;
use tokio::runtime::{Builder, Handle};
use zirbana_store::{Lost, Record, StoreError, Stored, files, updated, written};
use zirbana_types::{Name, Refusal, read};

// --- [CONSTANTS] -----------------------------------------------------------------------

const FULL: &str = include_str!("../fixtures/store/full.json");

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Joined(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the first command handed out no second")]
    Unhanded,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect() }

#[test]
fn a_record_is_written_whole_by_rename_at_mode_0600_under_folders_made_and_read_by_the_next_command() -> Result<(), Failure> {
    let (runtime, home, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let (folder, next, want) = (home.path().join("ann/.zirbana"), read::<Record>(FULL.as_bytes())?, serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(FULL))?);
    let store = folder.join("store");
    let (record, lock) = (store.join("tools.json"), store.join("tools.lock"));
    let (missing, ()) = runtime.block_on(updated(&store, &backend, |held| Ok((held.clone(), ()))))?;
    let before = fs_err::metadata(&record)?;
    let (returned, ()) = runtime.block_on(updated(&store, &backend, move |_| Ok((next, ()))))?;
    let (after, disk) = (fs_err::metadata(&record)?, serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_slice(&fs_err::read(&record)?))?);
    let (again, ()) = runtime.block_on(updated(&store, &backend, |held| Ok((held.clone(), ()))))?;
    assert!(missing.instances.is_empty(), "a backend with no record yet reads the empty record, under `ann/.zirbana/store` made: {missing:?}");
    assert_eq!([serde_json::to_value(&returned)?, disk, serde_json::to_value(&again)?], [want.clone(), want.clone(), want], "the record returned, on the disk, then read by the next command");
    assert_eq!(after.permissions().mode() & 0o777, 0o600, "the record is its user's alone");
    assert_ne!(before.ino(), after.ino(), "written by rename, a new file in place of the old");
    assert_eq!(files(&store, &backend), [record.clone(), lock.clone()], "the record and its lock under the store's folder");
    assert_eq!(listed(&store)?, BTreeSet::from([record, lock]), "the record and its lock alone, with no staged file left");
    Ok(())
}

#[test]
fn a_record_holding_a_field_this_engine_does_not_read_is_refused_naming_its_file_and_left_as_it_was() -> Result<(), Failure> {
    const LATER: &[u8] = br#"{"instances":{},"history":[]}"#;
    let (runtime, folder, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let file = folder.path().join("tools.json");
    fs_err::write(&file, LATER)?;
    let refused = runtime.block_on(updated(folder.path(), &backend, |held| Ok((held.clone(), ()))));
    assert_matches!(&refused, Err(StoreError::Unread { at: Stored::File(named), source: _ }) if *named == file, "a field the engine would drop on its next write");
    assert_eq!(fs_err::read(&file)?, LATER, "a refused record left as it was");
    Ok(())
}

#[test]
fn a_change_its_command_refuses_is_the_command_s_refusal_and_writes_no_record() -> Result<(), Failure> {
    let lost = || Ok::<_, Refusal>(nev![Lost { instance: Name::try_new("postgres")?, volume: "zirbana.tools.local.postgres".to_owned() }]);
    let (runtime, folder, backend, told) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?, lost()?);
    let refused = runtime.block_on(updated(folder.path(), &backend, move |_| Err::<(Record, ()), _>(StoreError::Lost(told))));
    let want = lost()?;
    assert_matches!(&refused, Err(StoreError::Lost(held)) if *held == want, "the change's own refusal");
    assert!(!fs_err::exists(folder.path().join("tools.json"))?, "a refused change writes no record");
    Ok(())
}

#[test]
fn lost_secrets_are_refused_naming_each_instance_and_its_volume_on_a_line_of_its_own() -> Result<(), Failure> {
    let lost = nev![
        Lost { instance: Name::try_new("postgres")?, volume: "zirbana.tools.local.postgres".to_owned() },
        Lost { instance: Name::try_new("valkey-cache")?, volume: "zirbana.tools.local.valkey-cache".to_owned() },
    ];
    assert_eq!(
        StoreError::Lost(lost).to_string(),
        concat!(
            "the store lacks a secret `postgres` reads, and its volume `zirbana.tools.local.postgres` may hold data written under it\n",
            "the store lacks a secret `valkey-cache` reads, and its volume `zirbana.tools.local.valkey-cache` may hold data written under it\n",
        ),
        "each lost instance and its volume, neither dropped nor merged"
    );
    Ok(())
}

#[test]
fn a_second_command_waits_on_the_lock_and_reads_what_the_first_wrote() -> Result<(), Failure> {
    const HELD: Duration = Duration::from_millis(500);
    let (runtime, folder, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let (next, want, second) = (read::<Record>(FULL.as_bytes())?, serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(FULL))?, Arc::new(OnceLock::new()));
    let (place, name, handed) = (folder.path().to_owned(), backend.clone(), Arc::clone(&second));
    runtime.block_on(updated(folder.path(), &backend, move |_| {
        handed.get_or_init(|| Handle::current().spawn(async move { updated(&place, &name, |held| Ok((held.clone(), ()))).await }));
        thread::sleep(HELD);
        Ok((next, ()))
    }))?;
    let waiting = Arc::into_inner(second).and_then(OnceLock::into_inner).ok_or(Failure::Unhanded)?;
    let (got, ()) = runtime.block_on(waiting)??;
    assert_eq!(serde_json::to_value(&got)?, want, "the second command, started {HELD:?} before the first wrote, read the first's record");
    Ok(())
}

#[test]
fn a_file_is_written_at_its_mode_under_folders_made() -> Result<(), Failure> {
    const SCRIPT: &[u8] = b"#!/bin/sh\nexec tofu \"$@\"\n";
    let folder = tempfile::tempdir()?;
    let program = folder.path().join("bin/tofu");
    written(&program, Permissions::from_mode(0o755), SCRIPT)?;
    assert_eq!((fs_err::read(&program)?, fs_err::metadata(&program)?.permissions().mode() & 0o777), (SCRIPT.to_vec(), 0o755), "a program its user runs and others read, in `bin` made");
    Ok(())
}

#[test]
fn a_source_failing_midway_leaves_the_file_as_it_was_with_no_staged_file() -> Result<(), Failure> {
    struct Cut;
    impl Read for Cut {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> { Err(io::ErrorKind::ConnectionReset.into()) }
    }
    let folder = tempfile::tempdir()?;
    let file = folder.path().join("tools.json");
    fs_err::write(&file, b"kept")?;
    let failed = written(&file, Permissions::from_mode(0o600), b"half".as_slice().chain(Cut));
    assert_matches!(&failed, Err(error) if error.kind() == io::ErrorKind::ConnectionReset, "the source's failure is the write's");
    assert_eq!((fs_err::read(&file)?, listed(folder.path())?), (b"kept".to_vec(), BTreeSet::from([file])), "the old file whole, and nothing staged beside it");
    Ok(())
}
