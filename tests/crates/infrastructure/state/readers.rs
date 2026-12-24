use core::assert_matches;
use std::sync::Arc;

use futures::TryStreamExt;
use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};
use secrecy::ExposeSecret;
use serde_json::json;
use zirbana_state::records::Intent;
use zirbana_state::{Environments, Readers, StateFailure, StateKey};

use crate::{Reply, Services, holder, over, writing};

// --- [FIXTURES] ------------------------------------------------------------------------

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn readers_hold_their_own_keys_and_can_change() -> Result<(), StateFailure> {
    let (memory, ann, bob) = (Arc::new(InMemory::new()), key()?, key()?);
    let seen_by = |key: &Arc<StateKey>| Environments { key: Some(Arc::clone(key)), ..over(Arc::clone(&memory)) };
    let claim = seen_by(&ann).claim::<Services>("production", writing("database"), &holder("ann")).await?;
    let request = claim.intend("database".into(), "create".into(), Intent::new(json!(null)), (), Timestamp::UNIX_EPOCH).await?;
    claim.complete(request, Some(Reply::Ready("db-1".into())), Some([("password".into(), "correct horse".into())].into()), Timestamp::UNIX_EPOCH).await?;
    let stored = memory.list(None).and_then(async |found| memory.get(&found.location).await?.bytes().await).try_collect::<Vec<_>>().await?.concat();
    assert!(!stored.windows(13).any(|window| window == b"correct horse"), "no object holds the secret in the clear");
    claim.release().await?;
    assert_matches!(seen_by(&bob).read::<Services>("production").await, Err(StateFailure::Key { .. }));
    let both = format!("{}{}", ann.readers(), bob.readers()).parse::<Readers>()?;
    seen_by(&ann).share::<Services>("production", both.clone(), &holder("ann")).await?;
    assert_eq!(seen_by(&bob).inspect::<Services>("production").await?.and_then(|held| held.readers), Some(both.clone()));
    seen_by(&bob).share::<Services>("production", bob.readers().clone(), &holder("bob")).await?;
    assert_matches!(seen_by(&ann).read::<Services>("production").await, Err(StateFailure::Key { .. }), "a removed reader cannot open the state again");
    let recorded = seen_by(&bob).read::<Services>("production").await?.record(&"database".into()).map(|record| record.outputs.clone());
    assert_eq!(recorded, Some([("password".into(), "correct horse".into())].into()));
    let plan = both.seal(b"reviewed plan")?;
    assert_eq!([&ann, &bob].map(|key| key.open(&plan).map(|plan| plan.expose_secret().to_vec()).ok()), [Some(b"reviewed plan".to_vec()), Some(b"reviewed plan".to_vec())]);
    Ok(())
}
