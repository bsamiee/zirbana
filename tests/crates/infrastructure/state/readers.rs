use core::assert_matches;
use std::sync::Arc;

use futures::TryStreamExt;
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};
use secrecy::ExposeSecret;
use zirbana_state::{Environment, Readers, Scope, StateFailure, StateKey};

use crate::{Claim, held, holder, over};

// --- [FIXTURES] ------------------------------------------------------------------------

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn readers_hold_their_own_keys_and_can_change() -> Result<(), StateFailure> {
    let (memory, ann, bob) = (Arc::new(InMemory::new()), key()?, key()?);
    let seen_by = |key: &Arc<StateKey>| Environment { key: Some(Arc::clone(key)), ..over(Arc::clone(&memory)) };
    let claim: Claim = seen_by(&ann).claim(Scope::write(["database"]), &holder("ann")).await?;
    claim.set("database".into(), Some("correct horse".into())).await?;
    let stored = memory.list(None).and_then(async |found| memory.get(&found.location).await?.bytes().await).try_collect::<Vec<_>>().await?.concat();
    assert!(!stored.windows(13).any(|window| window == b"correct horse"), "no object holds the value in the clear");
    claim.release().await?;
    assert_matches!(seen_by(&bob).inspect::<String, String>().await, Err(StateFailure::Key { .. }));
    let both = format!("{}{}", ann.readers(), bob.readers()).parse::<Readers>()?;
    seen_by(&ann).share::<String, String>(&both, &holder("ann")).await?;
    assert_eq!(seen_by(&bob).inspect::<String, String>().await?.readers.as_ref(), Some(&both));
    seen_by(&bob).share::<String, String>(bob.readers(), &holder("bob")).await?;
    assert_matches!(seen_by(&ann).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "a removed reader cannot open the state again");
    assert_eq!(held(&seen_by(&bob).inspect().await?.state), [("database", "correct horse")]);
    let plan = both.seal(b"reviewed plan")?;
    assert_eq!([&ann, &bob].map(|key| key.open(&plan).map(|plan| plan.expose_secret().to_vec()).ok()), [Some(b"reviewed plan".to_vec()), Some(b"reviewed plan".to_vec())]);
    Ok(())
}
