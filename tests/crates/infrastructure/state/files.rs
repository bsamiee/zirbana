use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::decoding::read;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana_state::errors::{StateFailure, StateLocation};
use zirbana_state::file::{files, update};

// --- [CONSTANTS] -----------------------------------------------------------------------

const FULL: &str = r#"{"instances":{"postgres":{"ports":[5432,6432]}}}"#;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    instances: BTreeMap<String, Value>,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[tokio::test]
async fn a_reader_keeps_the_old_record_while_publication_installs_the_whole_new_one() -> Result<(), Failure> {
    let listed = |folder: &Path| -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect() };
    let (home, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let (folder, next, want) = (home.path().join("ann/.zirbana"), read::<Contents>(FULL.as_bytes())?, read::<Value>(FULL.as_bytes())?);
    let store = folder.join("store");
    let (record, lock) = (store.join("tools.json"), store.join("tools.lock"));
    let missing = zirbana_state::file::read::<Contents>(&store, &backend).await?;
    assert!(missing.instances.is_empty() && !fs_err::exists(&store)?, "reading uninitialized state leaves the whole state directory absent");
    fs_err::create_dir_all(&store)?;
    fs_err::write(&record, br#"{"instances":{}}"#)?;
    let predecessor = fs_err::File::open(&record)?;
    let (returned, ()) = update(&store, &backend, move |previous: Contents| {
        assert!(previous.instances.is_empty(), "the writer received the existing empty record");
        Ok::<_, StateFailure>((next, ()))
    })
    .await?;
    let (after, disk) = (fs_err::metadata(&record)?, read::<Value>(&fs_err::read(&record)?)?);
    let (again, ()) = update(&store, &backend, |held: Contents| Ok::<_, StateFailure>((held, ()))).await?;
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

#[tokio::test]
async fn an_unreadable_record_never_reaches_the_writer() -> Result<(), Failure> {
    const LATER: &[u8] = br#"{"instances":{},"history":[]}"#;
    let (folder, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let file = folder.path().join("tools.json");
    fs_err::write(&file, LATER)?;
    let refused = update(folder.path(), &backend, |_| Err::<(Contents, ()), StateFailure>(io::Error::other("an unreadable record reached the writer").into())).await;
    assert_matches!(&refused, Err(StateFailure::Unread { at: StateLocation::File(named), source })
        if *named == file && source.to_string().contains("unknown field `history`"));
    assert_eq!(fs_err::read(&file)?, LATER, "a refused record left as it was");
    Ok(())
}

#[tokio::test]
async fn conflicting_writers_are_excluded_until_the_record_is_published() -> Result<(), Failure> {
    let (folder, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let [_, lock] = files(folder.path(), &backend);
    let next = read::<Contents>(FULL.as_bytes())?;
    let (_, contender) = update(folder.path(), &backend, move |_: Contents| {
        let contender = fs_err::OpenOptions::new().write(true).open(lock)?;
        assert_matches!(contender.try_lock(), Err(TryLockError::WouldBlock));
        Ok::<_, StateFailure>((next, contender))
    })
    .await?;
    assert_matches!(contender.try_lock(), Ok(()), "another writer can acquire the claim after publication");
    let [path, _] = files(folder.path(), &backend);
    assert_eq!(read::<Value>(&fs_err::read(path)?)?, read::<Value>(FULL.as_bytes())?);
    Ok(())
}
