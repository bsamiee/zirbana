use core::assert_matches;
use std::sync::Arc;

use futures::TryStreamExt;
use object_store::ObjectStore;
use object_store::memory::InMemory;
use secrecy::ExposeSecret;
use zirbana_state::{Environment, Files, Scope, StateFailure, StateKey};

use crate::{Claim, held, holder, over};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn state_moves_with_one_active_store() -> Result<(), Box<dyn core::error::Error>> {
    let (folder, memory) = (tempfile::tempdir()?, Arc::new(InMemory::new()));
    let laptop = over(Files::new(folder.path().to_owned()));
    let team = Environment { key: Some(Arc::new(StateKey::generate().expose_secret().parse()?)), ..over(Arc::clone(&memory)) };
    let moving = async |from: &Environment, to: &Environment| from.transfer::<String, String>(to, &holder("bob")).await;
    let claim: Claim = laptop.claim(Scope::write(["web"]), &holder("ann")).await?;
    claim.set("web".into(), Some("w1".into())).await?;
    assert_matches!(moving(&laptop, &team).await, Err(StateFailure::Held { .. }));
    claim.release().await?;
    let paused: Claim = laptop.claim(Scope::write(["api"]), &holder("eve")).await?;
    laptop.take_over(&Scope::everything()).await?;
    moving(&laptop, &team).await?;
    assert_matches!(paused.require_current().await, Err(StateFailure::Ended { .. }), "a move keeps an earlier holder fenced");
    assert_matches!(laptop.claim::<String, String>(Scope::write(["web"]), &holder("ann")).await, Err(StateFailure::Moved { to, .. }) if to.contains("InMemory"));
    let moved: Claim = team.claim(Scope::write(["web"]), &holder("ann")).await?;
    assert_eq!(held(&moved.state()), [("web", "w1")]);
    moved.set("web".into(), Some("w2".into())).await?;
    moved.release().await?;
    moving(&laptop, &team).await?;
    assert_matches!(moving(&laptop, &over(InMemory::new())).await, Err(StateFailure::Moved { .. }));
    assert_eq!(memory.list(None).try_collect::<Vec<_>>().await?.len(), 2, "a head and one checkpoint remain after every release");
    moving(&team, &laptop).await?;
    assert_matches!(moved.require_current().await, Err(StateFailure::Ended { .. }));
    assert_eq!(held(&Environment { key: team.key, ..laptop }.inspect().await?.state), [("web", "w2")], "state can move back");
    Ok(())
}
