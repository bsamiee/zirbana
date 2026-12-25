use core::assert_matches;
use core::error::Error;
use std::sync::Arc;

use futures::TryStreamExt;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use rstest::rstest;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use zirbana_faults::{Fault, sweep};
use zirbana_state::{Environment, Readers, Scope, StateFailure, StateKey};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Claim, LEASE, held, objects};

// --- [FIXTURES] ------------------------------------------------------------------------

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

fn both(ann: &StateKey, bob: &StateKey) -> Result<Readers, StateFailure> { format!("{}{}", ann.readers(), bob.readers()).parse() }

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
    let both = both(&ann, &bob)?;
    seen_by(&ann).share::<String, String>(&both, &holder("ann")).await?;
    assert_eq!(seen_by(&bob).inspect::<String, String>().await?.readers.as_ref(), Some(&both));
    seen_by(&bob).share::<String, String>(bob.readers(), &holder("bob")).await?;
    assert_matches!(seen_by(&ann).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "a removed reader cannot open the state again");
    assert_eq!(held(&seen_by(&bob).inspect().await?.state), [("database", "correct horse")]);
    let plan = both.seal(b"reviewed plan")?;
    assert_eq!([&ann, &bob].map(|key| key.open(&plan).map(|plan| plan.expose_secret().to_vec()).ok()), [Some(b"reviewed plan".to_vec()), Some(b"reviewed plan".to_vec())]);
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_share_cut_at_any_effect_ends_when_the_reader_who_stays_repeats_it(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::DroppedBefore, Fault::DroppedAfter, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let seen_by = |key: &Arc<StateKey>, store: &Memory| Environment { key: Some(Arc::clone(key)), ..over(store.clone()) };
        seen_by(&ann, &memory).share::<String, String>(&both(&ann, &bob)?, &holder("ann")).await?;
        let claim: Claim = seen_by(&bob, &memory).claim(Scope::everything(), &holder("bob")).await?;
        claim.set("database".into(), Some("correct horse".into())).await?;
        claim.release().await?;
        line.until_killed(seen_by(&ann, &memory.behind(line)).share::<String, String>(ann.readers(), &holder("ann"))).await;
        sleep(LEASE * 2).await;
        seen_by(&ann, &memory).share::<String, String>(ann.readers(), &holder("ann")).await?;
        assert_eq!(held(&seen_by(&ann, &memory).inspect().await?.state), [("database", "correct horse")], "{line}");
        assert_matches!(seen_by(&bob, &memory).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{line}");
        assert_eq!(objects(&over(memory)).await?, 2, "{line}: nothing sealed for the former readers stays");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn an_environment_starts_with_the_readers_of_one_its_key_opens() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Arc::new(InMemory::new()), key()?, key()?, key()?);
    let named = |name: &str, key: &Arc<StateKey>| Environment { key: Some(Arc::clone(key)), root: Path::from("shop").join(name), ..over(Arc::clone(&memory)) };
    let both = both(&ann, &bob)?;
    assert_matches!(named("staging", &ann).share::<String, String>(bob.readers(), &holder("ann")).await, Err(StateFailure::Key { .. }), "a reader cannot lock itself out");
    named("staging", &ann).share::<String, String>(&both, &holder("ann")).await?;
    for (name, opened, expected) in [("production", &bob, &both), ("preview", &eve, eve.readers())] {
        let claim: Claim = named(name, opened).claim(Scope::everything(), &holder("bob")).await?;
        claim.release().await?;
        assert_eq!(named(name, opened).readers().await?.as_ref(), Some(expected), "readers of {name}");
    }
    let stored = Environment { root: Path::from("shop"), ..over(Arc::clone(&memory)) }.stored().await?;
    assert_eq!(stored.iter().map(AsRef::as_ref).collect::<Vec<_>>(), ["shop/preview", "shop/production", "shop/staging"]);
    Ok(())
}
