use core::{assert_matches, error::Error, pin::pin, slice::from_ref, time::Duration};
use std::collections::BTreeSet;

use futures::StreamExt;
use object_store::memory::InMemory;
use object_store::{UpdateVersion, path::Path};
use rstest::rstest;
use tempfile::{NamedTempFile, TempDir};
use tokio::time::timeout;
use zirbana_faults::Fault;
use zirbana_state::store::Since;
use zirbana_state::{Files, Partition, Scope, StateFailure, Store};
use zirbana_state_tests::{Memory, holder, over};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn keeps(environment: &Partition) -> Result<(), StateFailure> {
    let (store, root) = (&*environment.store, environment.root.clone().join("store"));
    let (folder, beside) = (root.clone().join("conditions"), root.clone().join("conditions-2"));
    let (key, adjacent) = (folder.clone().join("head"), beside.clone().join("head"));
    let first = store.write(&key, None, "one".into()).await?;
    assert_matches!((&first, store.write(&key, None, "two".into()).await?), (Some(_), None), "{store} creates a key once");
    let second = store.write(&key, first.as_ref(), "two".into()).await?;
    assert_matches!((&second, store.write(&key, first.as_ref(), "three".into()).await?), (Some(_), None), "{store} replaces the current version alone");
    let found = store.read(&key).await?.map(|entry| (entry.version, entry.bytes));
    assert_eq!(found, second.clone().map(|version| (version, "two".into())), "{store} reads what it wrote last");
    assert_matches!(store.read_since(&key, second.as_ref()).await?, Since::Unchanged, "{store} answers a known version");
    assert_matches!(store.read_since(&key, first.as_ref()).await?, Since::Changed(Some(entry)) if entry.bytes == "two", "{store} answers a former version");
    store.write(&adjacent, None, "beside".into()).await?;
    assert_eq!(store.list(&folder).await?, from_ref(&key), "{store} ends a prefix at a separator");
    assert_eq!((store.folders(&root).await?, store.folders(&folder).await?), (BTreeSet::from([folder.clone(), beside]), BTreeSet::new()), "{store} names each folder once");
    store.remove(&key).await?;
    store.remove(&key).await?;
    assert_eq!(store.write(&key, second.as_ref(), "late".into()).await?, None, "{store} replaces no removed key");
    assert_eq!(store.list(&folder).await?, [], "{store} lists no removed key");
    store.remove(&adjacent).await?;

    let dated = environment.document::<u8>("dated");
    dated.write(&1).await?;
    let (at, now) = (dated.read_dated().await?.map(|(at, _)| at), environment.time().await?);
    assert!(at.is_some_and(|at| at <= now), "{store} dates a write at {at:?} and tells {now}");
    dated.remove().await?;

    let (ann, bob) = (holder("ann"), holder("bob"));
    let (first, second) = tokio::join!(environment.claim::<String, u8>(Scope::everything(), &ann), environment.claim::<String, u8>(Scope::everything(), &bob));
    assert_matches!((&first, &second), (Ok(_), Err(StateFailure::Held { .. })) | (Err(StateFailure::Held { .. }), Ok(_)), "{store} gives one of two claims at once");
    first.or(second)?.release().await
}

pub(crate) async fn notifies(environment: &Partition) -> Result<(), StateFailure> {
    let document = environment.document::<u8>("announced");
    let mut changes = pin!(document.changes(Duration::from_hours(1)));
    changes.next().await.transpose()?;
    for version in 1..=3 {
        document.write(&version).await?;
        let change = timeout(Duration::from_secs(20), changes.next()).await.ok().flatten().transpose()?;
        assert_eq!(change, Some(Some(version)), "{} tells of a version before the next question", environment.store);
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn stores_without_a_server_keep_records() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let files = over(Files::new(folder.path().to_owned()));
    for environment in [&files, &over(InMemory::new()), &over(Memory::default())] {
        keeps(environment).await?;
    }
    Ok(notifies(&files).await?)
}

#[tokio::test]
async fn files_a_crash_left_staged_are_no_records() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let _staged = NamedTempFile::new_in(folder.path())?;
    assert_matches!(&*Files::new(folder.path().to_owned()).list(&Path::default()).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_lost_write_over_a_removed_record_is_reported() -> object_store::Result<()> {
    let (memory, key) = (Memory::default(), Path::from("record"));
    let version = memory.write(&key, None, "one".into()).await?;
    memory.remove(&key).await?;
    let store: &dyn Store = &memory.behind(&Fault::LostRequest.at(0));
    let answer = store.write_confirmed(&key, version.as_ref(), &"two".into()).await;
    assert_matches!(answer, Err(object_store::Error::Generic { .. }), "nobody knows whether another writer refused it");
    Ok(())
}

#[rstest]
#[case::creation(|at: Option<&UpdateVersion>| at.is_none())]
#[case::replacement(|at: Option<&UpdateVersion>| at.is_some())]
#[tokio::test]
async fn state_requires_conditional_creation_and_replacement(#[case] ignores: fn(Option<&UpdateVersion>) -> bool) {
    let environment = over(Memory::default().ignoring(ignores));
    assert_matches!(environment.document::<u8>("published").write(&1).await, Err(StateFailure::Unconditional { .. }), "a document");
    assert_matches!(environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await, Err(StateFailure::Unconditional { .. }), "a claim");
}
