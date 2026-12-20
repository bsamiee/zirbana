use core::assert_matches;
use std::collections::BTreeSet;
use std::fs::TryLockError;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nonempty_collections::nev;
use serde_json::Value;
use tokio::runtime::Builder;
use zirbana_document::error::Refusal;
use zirbana_document::names::Name;
use zirbana_document::wire::read;
use zirbana_state::error::{StateError, StateLocation};
use zirbana_state::file::{files, read_file, update};
use zirbana_state::record::{Lost, Record};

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
    Store(#[from] StateError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[test]
fn a_record_is_written_whole_by_rename_at_mode_0600_under_folders_made_and_read_by_the_next_command() -> Result<(), Failure> {
    let listed = |folder: &Path| -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect() };
    let (runtime, home, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let (folder, next, want) = (home.path().join("ann/.zirbana"), read::<Record>(FULL.as_bytes())?, read::<Value>(FULL.as_bytes())?);
    let store = folder.join("store");
    let (record, lock) = (store.join("tools.json"), store.join("tools.lock"));
    let missing = runtime.block_on(read_file(&store, &backend))?;
    assert!(missing.instances.is_empty() && !fs_err::exists(&store)?, "reading uninitialized state leaves the whole state directory absent");
    fs_err::create_dir_all(&store)?;
    fs_err::write(&record, br#"{"instances":{}}"#)?;
    let predecessor = fs_err::File::open(&record)?;
    let (returned, ()) = runtime.block_on(update(&store, &backend, move |previous| {
        assert!(previous.instances.is_empty(), "the writer received the existing empty record");
        Ok((next, ()))
    }))?;
    let (after, disk) = (fs_err::metadata(&record)?, read::<Value>(&fs_err::read(&record)?)?);
    let (again, ()) = runtime.block_on(update(&store, &backend, |held| Ok((held, ()))))?;
    assert_eq!([serde_json::to_value(&returned)?, disk, serde_json::to_value(&again)?], [want.clone(), want.clone(), want], "the record returned, on the disk, then read by the next command");
    assert_eq!(after.permissions().mode() & 0o777, 0o600, "the record is its user's alone");
    assert_eq!(after.ino(), fs_err::metadata(&record)?.ino(), "a change that returns the previous record keeps the same file");
    assert_ne!(predecessor.metadata()?.ino(), after.ino(), "publishing replaces the original file still held by a reader");
    let earlier = io::read_to_string(predecessor)?;
    assert_eq!(earlier, r#"{"instances":{}}"#, "a reader that opened before publication still sees the whole earlier record");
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
    let refused = runtime.block_on(update(folder.path(), &backend, |held| Ok((held, ()))));
    assert_matches!(&refused, Err(StateError::Unread { at: StateLocation::File(named), source }) if *named == file && source.path().to_string() == "history", "the new field is the reason the existing file cannot be opened");
    assert_eq!(fs_err::read(&file)?, LATER, "a refused record left as it was");
    Ok(())
}

#[test]
fn refusing_a_change_keeps_the_existing_bytes_and_names_all_lost_volumes() -> Result<(), Failure> {
    let loss = || {
        Ok::<_, Refusal>(nev![
            Lost { instance: Name::try_new("postgres")?, volume: "zirbana.tools.local.postgres".to_owned() },
            Lost { instance: Name::try_new("valkey-cache")?, volume: "zirbana.tools.local.valkey-cache".to_owned() },
        ])
    };
    let (runtime, folder, backend, told) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?, loss()?);
    let file = folder.path().join("tools.json");
    fs_err::write(&file, FULL)?;
    let before = fs_err::metadata(&file)?;
    let refused = runtime.block_on(update(folder.path(), &backend, move |_| Err::<(Record, ()), _>(StateError::Lost(told))));
    let want = loss()?;
    assert_matches!(&refused, Err(StateError::Lost(held)) if *held == want, "a refused update returns the operation's losses intact");
    assert_eq!((fs_err::read_to_string(&file)?, fs_err::metadata(&file)?.ino()), (FULL.to_owned(), before.ino()), "a refused update leaves the original file in place");
    assert_eq!(
        StateError::Lost(want).to_string(),
        concat!(
            "the store lacks a secret `postgres` reads, and its volume `zirbana.tools.local.postgres` may hold data written under it\n",
            "the store lacks a secret `valkey-cache` reads, and its volume `zirbana.tools.local.valkey-cache` may hold data written under it",
        ),
        "each lost instance and its volume, neither dropped nor merged"
    );
    Ok(())
}

#[test]
fn conflicting_writers_are_excluded_until_the_record_is_published() -> Result<(), Failure> {
    let (runtime, folder, backend) = (Builder::new_current_thread().build()?, tempfile::tempdir()?, Name::try_new("tools")?);
    let [_, lock] = files(folder.path(), &backend);
    let next = read::<Record>(FULL.as_bytes())?;
    let (_, contender) = runtime.block_on(update(folder.path(), &backend, move |_| {
        let contender = fs_err::OpenOptions::new().write(true).open(lock)?;
        assert_matches!(contender.try_lock(), Err(TryLockError::WouldBlock));
        Ok((next, contender))
    }))?;
    assert_matches!(contender.try_lock(), Ok(()), "another writer can acquire the claim after publication");
    let [path, _] = files(folder.path(), &backend);
    assert_eq!(read::<Value>(&fs_err::read(path)?)?, read::<Value>(FULL.as_bytes())?);
    Ok(())
}
