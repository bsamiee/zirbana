use core::assert_matches;
use std::collections::BTreeSet;
use std::fs::TryLockError;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rand::SeedableRng;
use rand::rngs::StdRng;
use serde_json::Value;
use zirbana_document::error::Refusal;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_document::wire::read;
use zirbana_state::error::{StateFailure, StateLocation};
use zirbana_state::file::{files, update};
use zirbana_state::record::{CredentialRequest, Lost, Record, draw_secrets};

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
    Store(#[from] StateFailure),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[tokio::test]
async fn a_reader_keeps_the_old_record_while_publication_installs_the_whole_new_one() -> Result<(), Failure> {
    let listed = |folder: &Path| -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect() };
    let (home, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let (folder, next, want) = (home.path().join("ann/.zirbana"), read::<Record>(FULL.as_bytes())?, read::<Value>(FULL.as_bytes())?);
    let store = folder.join("store");
    let (record, lock) = (store.join("tools.json"), store.join("tools.lock"));
    let missing = zirbana_state::file::read(&store, &backend).await?;
    assert!(missing.instances.is_empty() && !fs_err::exists(&store)?, "reading uninitialized state leaves the whole state directory absent");
    fs_err::create_dir_all(&store)?;
    fs_err::write(&record, br#"{"instances":{}}"#)?;
    let predecessor = fs_err::File::open(&record)?;
    let (returned, ()) = update(&store, &backend, move |previous| {
        assert!(previous.instances.is_empty(), "the writer received the existing empty record");
        Ok((next, ()))
    })
    .await?;
    let (after, disk) = (fs_err::metadata(&record)?, read::<Value>(&fs_err::read(&record)?)?);
    let (again, ()) = update(&store, &backend, |held| Ok((held, ()))).await?;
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
    let refused = update::<()>(folder.path(), &backend, |_| Err(io::Error::other("an unreadable record reached the writer").into())).await;
    assert_matches!(&refused, Err(StateFailure::Unread { at: StateLocation::File(named), source })
        if *named == file && source.path().to_string() == "history" && source.inner().to_string().contains("unknown field `history`"));
    assert_eq!(fs_err::read(&file)?, LATER, "a refused record left as it was");
    Ok(())
}

#[tokio::test]
async fn a_lost_credential_refuses_the_whole_file_update_and_names_each_volume() -> Result<(), Failure> {
    let (folder, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let file = folder.path().join("tools.json");
    fs_err::write(&file, FULL)?;
    let before = fs_err::metadata(&file)?;
    let [store, cache] = [super::volume("seaweedfs"), super::volume("valkey-cache")];
    let requests = [
        CredentialRequest { instance: Name::try_new("staging")?, volume: None, secrets: &[Generated::Password] },
        CredentialRequest { instance: Name::try_new("seaweedfs")?, volume: Some(&store), secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey] },
        CredentialRequest { instance: Name::try_new("valkey-cache")?, volume: Some(&cache), secrets: &[Generated::Password] },
    ];
    let refused = update(folder.path(), &backend, |held| {
        let next = draw_secrets(held, &requests, &BTreeSet::from([store.clone(), cache.clone()]), StdRng::seed_from_u64(286)).map_err(StateFailure::Lost)?;
        Ok((next, ()))
    })
    .await;
    assert_matches!(&refused, Err(StateFailure::Lost(lost)) if lost.iter().map(|Lost { instance, volume }| (instance.as_ref(), volume.as_str())).collect::<Vec<_>>()
        == [("seaweedfs", store.as_str()), ("valkey-cache", cache.as_str())]);
    assert_eq!((fs_err::read_to_string(&file)?, fs_err::metadata(&file)?.ino()), (FULL.to_owned(), before.ino()), "a refused update leaves the original file in place");
    Ok(())
}

#[tokio::test]
async fn conflicting_writers_are_excluded_until_the_record_is_published() -> Result<(), Failure> {
    let (folder, backend) = (tempfile::tempdir()?, Name::try_new("tools")?);
    let [_, lock] = files(folder.path(), &backend);
    let next = read::<Record>(FULL.as_bytes())?;
    let (_, contender) = update(folder.path(), &backend, move |_| {
        let contender = fs_err::OpenOptions::new().write(true).open(lock)?;
        assert_matches!(contender.try_lock(), Err(TryLockError::WouldBlock));
        Ok((next, contender))
    })
    .await?;
    assert_matches!(contender.try_lock(), Ok(()), "another writer can acquire the claim after publication");
    let [path, _] = files(folder.path(), &backend);
    assert_eq!(read::<Value>(&fs_err::read(path)?)?, read::<Value>(FULL.as_bytes())?);
    Ok(())
}
