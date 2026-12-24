use core::any::Any;
use core::assert_matches;
use core::sync::atomic::{AtomicU8, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{ObjectStoreExt, Result, UpdateVersion};
use serde_json::json;
use zirbana_state::records::Intent;
use zirbana_state::store::Stored;
use zirbana_state::{Files, StateFailure, Store};

use crate::{Services, environments, holder, over, writing};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("a store that loses replies")]
struct Lossy {
    held: InMemory,
    writes: AtomicU8,
}

#[async_trait]
impl Store for Lossy {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { Store::read(&self.held, key).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let written = Store::write(&self.held, key, at, bytes).await?;
        match self.writes.fetch_add(1, Ordering::Relaxed) % 3 {
            0 => Ok(written),
            1 => Ok(None),
            _ => Err(object_store::Error::Generic { store: "lossy", source: "the reply was lost".into() }),
        }
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { Store::list(&self.held, prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> { Store::remove(&self.held, key).await }
}

#[derive(Debug, derive_more::Display)]
#[display("a store that ignores conditions")]
struct Overwriting(InMemory);

#[async_trait]
impl Store for Overwriting {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { Store::read(&self.0, key).await }

    async fn write(&self, key: &Path, _: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> { self.0.put(key, bytes.into()).await.map(|written| Some(written.into())) }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { Store::list(&self.0, prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> { Store::remove(&self.0, key).await }

    async fn hold(&self, _: &Path) -> Result<Option<Box<dyn Any + Send + Sync>>> { Ok(Some(Box::new(()))) }
}

async fn conforms(store: &dyn Store) -> Result<()> {
    let (key, other) = (Path::from("shop/production/head"), Path::from("shop/production-2/head"));
    let first = store.write(&key, None, "one".into()).await?;
    assert_matches!((&first, store.write(&key, None, "two".into()).await?), (Some(_), None), "{store} creates a key once");
    let second = store.write(&key, first.as_ref(), "two".into()).await?;
    assert_matches!((&second, store.write(&key, first.as_ref(), "three".into()).await?), (Some(_), None), "{store} replaces the current version alone");
    let held = store.read(&key).await?.map(|found| (Some(found.version), found.bytes));
    assert_eq!(held, Some((second.clone(), "two".into())), "{store} reads the version it wrote");
    store.write(&other, None, "other".into()).await?;
    assert_eq!(store.list(&Path::from("shop/production")).await?, core::slice::from_ref(&key), "{store} ends a prefix at a separator");
    store.remove(&key).await?;
    store.remove(&key).await?;
    assert_eq!(store.write(&key, second.as_ref(), "late".into()).await?, None, "{store} replaces no removed key");
    assert_eq!(store.list(&Path::from("shop/production")).await?.len(), 0, "{store} lists no removed key");
    store.remove(&other).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn every_store_checks_its_conditions() -> Result<(), Box<dyn core::error::Error>> {
    let folder = tempfile::tempdir()?;
    conforms(&Files::new(folder.path().to_owned())).await?;
    conforms(&InMemory::new()).await?;
    Ok(())
}

#[tokio::test]
async fn a_lost_reply_neither_repeats_nor_drops_a_change() -> Result<(), StateFailure> {
    let environments = over(Lossy { held: InMemory::new(), writes: AtomicU8::new(0) });
    let claim = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
    let mut requests = Vec::new();
    for address in 0..9 {
        requests.push(claim.intend(address.to_string(), "create".into(), Intent::new(json!(address)), (), Timestamp::UNIX_EPOCH).await?);
    }
    claim.release().await?;
    let state = environments.read::<Services>("production").await?;
    assert_eq!(state.requests().map(|request| request.id).collect::<Vec<_>>(), requests);
    Ok(())
}

#[tokio::test]
async fn a_store_that_ignores_conditions_holds_no_claim() {
    let refused = over(Overwriting(InMemory::new())).claim::<Services>("production", writing(""), &holder("ann")).await;
    assert_matches!(refused, Err(StateFailure::Unconditional { .. }));
}

#[tokio::test]
async fn a_local_claim_ends_with_its_process() -> Result<(), Box<dyn core::error::Error>> {
    let folder = tempfile::tempdir()?;
    let environments = over(Files::new(folder.path().to_owned()));
    let crashed = environments.claim::<Services>("production", writing("web"), &holder("ann")).await?;
    let request = crashed.intend("web".into(), "create".into(), Intent::new(json!(1)), (), Timestamp::UNIX_EPOCH).await?;
    assert_matches!(environments.claim::<Services>("production", writing("web"), &holder("bob")).await, Err(StateFailure::Held { .. }));
    drop(crashed);
    let next = environments.claim::<Services>("production", writing("web"), &holder("bob")).await?;
    assert!(next.state().request(request).is_some());
    next.release().await?;
    Ok(())
}

#[tokio::test]
async fn an_entry_costs_its_own_size() -> Result<(), StateFailure> {
    let environments = environments();
    let claim = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
    for address in 0..64 {
        claim.intend(address.to_string(), "create".into(), Intent::new(json!("x".repeat(256))), (), Timestamp::UNIX_EPOCH).await?;
    }
    let entries = environments.store.list(&Path::from("shop/production/journal")).await?;
    let mut sizes = Vec::new();
    for entry in &entries {
        sizes.extend(environments.store.read(entry).await?.map(|held| held.bytes.len()));
    }
    assert_eq!((sizes.len(), sizes.iter().max().is_some_and(|largest| *largest < 1024)), (64, true), "each request writes its own entry and no earlier one");
    claim.release().await?;
    Ok(())
}

#[tokio::test]
async fn every_operation_can_run_on_another_task() -> Result<(), Box<dyn core::error::Error>> {
    let (environments, target) = (environments(), environments());
    let deployment = async move {
        let claim = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
        claim.intend("web".into(), "create".into(), Intent::new(json!(1)), (), Timestamp::UNIX_EPOCH).await?;
        claim.checkpoint().await?;
        claim.release().await?;
        environments.take_over::<Services>("production", [String::new()]).await?;
        environments.transfer::<Services>("production", &target, &holder("ann")).await?;
        target.read::<Services>("production").await
    };
    assert_eq!(tokio::spawn(deployment).await??.requests().count(), 1);
    Ok(())
}
