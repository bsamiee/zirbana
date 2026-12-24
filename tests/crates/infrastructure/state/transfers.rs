use core::assert_matches;
use std::sync::Arc;

use futures::TryStreamExt;
use jiff::Timestamp;
use object_store::ObjectStore;
use object_store::memory::InMemory;
use secrecy::ExposeSecret;
use serde_json::json;
use zirbana_state::records::Intent;
use zirbana_state::{Environments, Files, StateFailure, StateKey};

use crate::{Reply, Services, holder, over, writing};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn state_moves_with_one_active_store() -> Result<(), Box<dyn core::error::Error>> {
    let (folder, memory) = (tempfile::tempdir()?, Arc::new(InMemory::new()));
    let laptop = over(Files::new(folder.path().to_owned()));
    let team = Environments { key: Some(Arc::new(StateKey::generate().expose_secret().parse()?)), ..over(Arc::clone(&memory)) };
    let claim = laptop.claim::<Services>("production", writing("web"), &holder("ann")).await?;
    let open = claim.intend("web".into(), "create".into(), Intent::new(json!(1)), (), Timestamp::UNIX_EPOCH).await?;
    assert_matches!(laptop.transfer::<Services>("production", &team, &holder("bob")).await, Err(StateFailure::Held { .. }));
    claim.release().await?;
    let paused = laptop.claim::<Services>("production", writing("api"), &holder("eve")).await?;
    laptop.take_over::<Services>("production", ["api".to_owned()]).await?;
    laptop.transfer::<Services>("production", &team, &holder("bob")).await?;
    assert_matches!(paused.require_current().await, Err(StateFailure::Ended { .. }), "a move keeps an earlier holder fenced");
    assert_matches!(laptop.claim::<Services>("production", writing("web"), &holder("ann")).await, Err(StateFailure::Moved { to, .. }) if to.contains("InMemory"));
    let moved = team.claim::<Services>("production", writing("web"), &holder("ann")).await?;
    moved.receive(open, Reply::Accepted("w1".into())).await?;
    let next = moved.state().latest(&"web".into()).map(|request| (request.id, request.receipts.len()));
    assert_eq!(next, Some((open, 1)), "an open request keeps its identity in the new store");
    moved.release().await?;
    laptop.transfer::<Services>("production", &team, &holder("bob")).await?;
    let elsewhere = over(InMemory::new());
    assert_matches!(laptop.transfer::<Services>("production", &elsewhere, &holder("bob")).await, Err(StateFailure::Moved { .. }));
    assert_eq!(memory.list(None).try_collect::<Vec<_>>().await?.len(), 2, "a head and one checkpoint remain after every release");
    Ok(())
}
