use core::assert_matches;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{ObjectStore, Result, UpdateVersion};
use secrecy::ExposeSecret;
use zirbana_state::store::Stored;
use zirbana_state::{Environment, Files, Scope, StateFailure, StateKey, Store};

use crate::{Claim, held, holder, over};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("{held}")]
struct Dying {
    held: Arc<InMemory>,
    left: Arc<AtomicUsize>,
}

impl Dying {
    fn spend(&self) -> Result<usize> {
        let dead = |_| object_store::Error::Generic { store: "dying", source: "the program died".into() };
        self.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).map_err(dead)
    }

    fn replied<T>(&self, left: usize, written: T) -> Result<T> { if left > 1 { Ok(written) } else { self.spend().map(|_| written) } }
}

#[async_trait]
impl Store for Dying {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.replied(self.left.load(Ordering::Relaxed) + 1, Store::read(&self.held, key).await?) }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let left = self.spend()?;
        self.replied(left, Store::write(&self.held, key, at, bytes).await?)
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { Store::list(&self.held, prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> {
        let left = self.spend()?;
        self.replied(left, Store::remove(&self.held, key).await?)
    }
}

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
    assert_eq!(ObjectStore::list(&memory, None).try_collect::<Vec<_>>().await?.len(), 2, "a head and one checkpoint remain after every release");
    moving(&team, &laptop).await?;
    assert_matches!(moved.require_current().await, Err(StateFailure::Ended { .. }));
    let back = laptop.inspect::<String, String>().await?;
    assert_eq!((held(&back.state), back.readers), (vec![("web", "w2")], None), "state can move back, and a store without a key keeps it in plain text");
    Ok(())
}

#[tokio::test]
async fn a_move_stopped_at_any_write_leaves_one_writer_and_finishes_when_repeated() -> Result<(), StateFailure> {
    let mut stops = 0;
    for budget in 0_usize.. {
        let (origin, target, left) = (Arc::new(InMemory::new()), Arc::new(InMemory::new()), Arc::new(AtomicUsize::new(budget)));
        let claim: Claim = over(Arc::clone(&origin)).claim(Scope::everything(), &holder("ann")).await?;
        claim.set("web".into(), Some("w1".into())).await?;
        claim.release().await?;
        let dying = |held: &Arc<InMemory>| over(Dying { held: Arc::clone(held), left: Arc::clone(&left) });
        let stopped = dying(&origin).transfer::<String, String>(&dying(&target), &holder("bob")).await;
        let (from, to) = (over(Arc::clone(&origin)), over(Arc::clone(&target)));
        from.take_over(&Scope::everything()).await?;
        let mut writers = Vec::new();
        for (name, environment) in [("origin", &from), ("target", &to)] {
            if let Ok(next) = environment.claim::<String, String>(Scope::everything(), &holder("eve")).await {
                writers.extend((!next.state().is_empty()).then_some(name));
                next.release().await?;
            }
        }
        if stopped.is_ok() && left.load(Ordering::Relaxed) > 0 {
            assert_eq!(writers, ["target"], "after {stops} stops");
            break;
        }
        assert!(writers.len() <= 1, "{writers:?} hold state for writers after {budget} writes");
        stops += 1;
        from.transfer::<String, String>(&to, &holder("bob")).await?;
        assert_eq!(held(&to.inspect().await?.state), [("web", "w1")], "moved again after {budget} writes");
        assert_matches!(from.claim::<String, String>(Scope::everything(), &holder("ann")).await, Err(StateFailure::Moved { .. }));
    }
    assert!(stops > 10, "the move wrote {stops} times");
    Ok(())
}

#[tokio::test]
async fn a_move_cut_short_belongs_to_the_state_that_began_it() -> Result<(), StateFailure> {
    let mut arriving = 0;
    for budget in 0_usize.. {
        let (first, second, target, left) = (Arc::new(InMemory::new()), over(InMemory::new()), Arc::new(InMemory::new()), Arc::new(AtomicUsize::new(budget)));
        let origin = over(Arc::clone(&first));
        for (environment, value) in [(&origin, "first"), (&second, "second")] {
            let claim: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
            claim.set("web".into(), Some(value.into())).await?;
            claim.release().await?;
        }
        let copy = over(first.fork());
        let dying = |held: &Arc<InMemory>| over(Dying { held: Arc::clone(held), left: Arc::clone(&left) });
        let is_done = dying(&first).transfer::<String, String>(&dying(&target), &holder("ann")).await.is_ok() && left.load(Ordering::Relaxed) > 0;
        origin.take_over(&Scope::everything()).await?;
        let to = over(Arc::clone(&target));
        if matches!(to.inspect::<String, String>().await, Err(StateFailure::Arriving { .. })) {
            arriving += 1;
            for stranger in [&second, &copy] {
                assert_matches!(stranger.transfer::<String, String>(&to, &holder("bob")).await, Err(StateFailure::Arriving { holder, .. }) if holder.user == "ann");
            }
            origin.transfer::<String, String>(&to, &holder("ann")).await?;
            assert_eq!(held(&to.inspect().await?.state), [("web", "first")], "after {budget} writes");
        }
        if is_done {
            break;
        }
    }
    assert!(arriving > 0, "no write left the destination half moved");
    Ok(())
}

#[tokio::test]
async fn a_store_that_moved_on_takes_back_only_what_left_it() -> Result<(), StateFailure> {
    let (first, second, third) = (InMemory::new(), over(InMemory::new()), over(InMemory::new()));
    let write = async |environment: &Environment, value: &str| {
        let claim: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        claim.set("web".into(), Some(value.into())).await?;
        claim.release().await
    };
    let moving = async |from: &Environment, to: &Environment| from.transfer::<String, String>(to, &holder("ann")).await;
    let (stranger, copy) = (over(InMemory::new()), {
        write(&over(first.clone()), "one").await?;
        over(first.fork())
    });
    let first = over(first);
    write(&stranger, "other").await?;
    moving(&first, &second).await?;
    for older in [&stranger, &copy] {
        assert_matches!(moving(older, &first).await, Err(StateFailure::Moved { .. }));
    }
    write(&second, "two").await?;
    moving(&second, &third).await?;
    moving(&third, &first).await?;
    assert_eq!(held(&first.inspect().await?.state), [("web", "two")]);
    Ok(())
}
