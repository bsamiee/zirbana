use core::{assert_matches, error::Error};
use std::sync::Arc;

use futures::{FutureExt, future::join_all};
use object_store::path::Path;
use proptest::{prelude::prop_assert_eq, property_test, sample::Index, test_runner::TestCaseError};
use rstest::rstest;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use zirbana_faults::{Fault, interleaved, order, paused, sweep};
use zirbana_state::{Environment, Readers, Scope, StateFailure, StateKey, Store};
use zirbana_state_tests::{Memory, holder, over};

use crate::{entries, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const PLAINTEXT: &str = "correct horse";

// --- [FIXTURES] ------------------------------------------------------------------------

fn encrypted(memory: &Memory, key: &Arc<StateKey>) -> Environment { Environment { key: Some(Arc::clone(key)), ..over(memory.clone()) } }

fn shared_readers(ann: &StateKey, bob: &StateKey) -> Result<Readers, StateFailure> { format!("{}{}", ann.readers(), bob.readers()).parse() }

async fn plaintext_objects(memory: &Memory) -> Result<Vec<Path>, StateFailure> {
    let read = async |path: Path| {
        let stored = memory.read(&path).await?;
        let found = stored.is_some_and(|entry| entry.bytes.windows(PLAINTEXT.len()).any(|window| window == PLAINTEXT.as_bytes()));
        Ok::<_, StateFailure>(found.then_some(path))
    };
    join_all(memory.list(&Path::default()).await?.into_iter().map(read)).await.into_iter().filter_map(Result::transpose).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn only_named_readers_can_open_a_sealed_plan() -> Result<(), StateFailure> {
    let (ann, bob, eve) = (key()?, key()?, key()?);
    let plan = shared_readers(&ann, &bob)?.seal(b"reviewed plan")?;
    for reader in [&ann, &bob] {
        assert_eq!(reader.open(&plan)?.expose_secret(), b"reviewed plan");
    }
    assert_matches!(eve.open(&plan), Err(StateFailure::Key { .. }));
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_remaining_reader_can_retry_an_interrupted_revocation(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let readers = shared_readers(&ann, &bob)?;
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let owner = encrypted(&memory, &ann);
        owner.share::<String, String>(&readers, &holder("ann")).await?;
        let claim = encrypted(&memory, &bob).claim::<String, String>(Scope::everything(), &holder("bob")).await?;
        claim.set("database".into(), Some(PLAINTEXT.into())).await?;
        assert_eq!(plaintext_objects(&memory).await?, [], "no object holds the value in the clear");
        claim.release().await?;
        line.until_killed(encrypted(&memory.behind(line), &ann).share::<String, String>(ann.readers(), &holder("ann"))).await;
        sleep(owner.lease * 2).await;
        owner.share::<String, String>(ann.readers(), &holder("ann")).await?;
        assert_eq!(entries(&owner.inspect().await?.state), [("database", PLAINTEXT)], "{line}");
        assert_matches!(encrypted(&memory, &bob).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{line}");
        assert_eq!(object_count(&owner).await?, 2, "{line} obsolete records removed");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn the_first_claim_with_a_key_seals_an_environment_that_began_without_one(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let ann = key()?;
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let owner = encrypted(&memory, &ann);
        let plain = over(memory.clone()).claim::<String, String>(Scope::write(["database"]), &holder("bob")).await?;
        plain.set("database".into(), Some(PLAINTEXT.into())).await?;
        let blocked = owner.claim::<String, String>(Scope::write(["app"]), &holder("ann")).await;
        assert_matches!(blocked, Err(StateFailure::Held { address: Some(address), .. }) if address == "database", "{line} active plaintext writer");
        plain.release().await?;

        line.until_killed(encrypted(&memory.behind(line), &ann).claim::<String, String>(Scope::write(["app"]), &holder("ann"))).await;
        sleep(owner.lease * 2).await;
        let claim = owner.claim::<String, String>(Scope::write(["app"]), &holder("ann")).await?;
        claim.set("app".into(), Some(PLAINTEXT.into())).await?;
        claim.release().await?;
        assert_eq!(plaintext_objects(&memory).await?, [], "{line} plaintext records");
        assert_eq!(entries(&owner.inspect().await?.state), [("app", PLAINTEXT), ("database", PLAINTEXT)], "{line}");
        assert_matches!(over(memory).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{line}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[property_test]
fn concurrent_plain_writes_and_transfers_leave_encrypted_values_sealed(#[strategy = order()] order: Vec<Index>) {
    let (memory, ann) = (Memory::default(), key()?);
    let (sealed, origin) = (encrypted(&memory, &ann), over(Memory::default()));
    let writing = async |environment: Environment, address: &'static str, value: &str| {
        let claim = match environment.claim::<String, String>(Scope::write([address]), &holder(address)).await {
            Err(StateFailure::Held { .. } | StateFailure::Key(_) | StateFailure::Arriving { .. }) => return Ok(()),
            claimed => claimed?,
        };
        claim.set(address.into(), Some(value.into())).await?;
        claim.release().await
    };
    let moving = async || match origin.transfer::<String, String>(&sealed, &holder("eve")).await {
        Err(StateFailure::Held { .. } | StateFailure::Conflict { .. }) => Ok(()),
        moved => moved,
    };
    paused(async {
        writing(origin.clone(), "database", PLAINTEXT).await?;
        let programs = [writing(sealed.clone(), "app", PLAINTEXT).boxed_local(), writing(over(memory.clone()), "plain", "nothing").boxed_local(), moving().boxed_local()];
        interleaved(&order, programs).await.into_iter().collect::<Result<(), StateFailure>>()?;
        prop_assert_eq!(plaintext_objects(&memory).await?, [], "plaintext records after concurrent writes and transfer");
        Ok::<_, TestCaseError>(())
    })??;
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn transferred_state_inherits_readers_from_the_destination_store(
    #[values(true, false)] has_key: bool,
    #[values(Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let readers = shared_readers(&ann, &bob)?;
    sweep(fault, 1, async |line| {
        let (memory, plain) = (Memory::default(), over(Memory::default()));
        let staging = Environment { root: Path::from("shop/staging"), ..encrypted(&memory, &ann) };
        staging.share::<String, String>(&readers, &holder("ann")).await?;
        let claim = plain.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
        claim.set("database".into(), Some(PLAINTEXT.into())).await?;
        claim.release().await?;

        let origin = Environment { key: has_key.then(|| Arc::clone(&ann)), ..plain };
        line.until_killed(origin.transfer::<String, String>(&encrypted(&memory.behind(line), &ann), &holder("ann"))).await;
        sleep(origin.lease * 2).await;
        origin.transfer::<String, String>(&encrypted(&memory, &ann), &holder("ann")).await?;
        assert_eq!(entries(&encrypted(&memory, &bob).inspect().await?.state), [("database", PLAINTEXT)], "{line} inherited reader");
        assert_eq!(plaintext_objects(&memory).await?, [], "{line}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn new_environments_inherit_readers_only_from_accessible_environments() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let named = |name: &str, key: &Arc<StateKey>| Environment { root: Path::from("shop").join(name), ..encrypted(&memory, key) };
    let readers = shared_readers(&ann, &bob)?;
    assert_matches!(named("staging", &ann).share::<String, String>(bob.readers(), &holder("ann")).await, Err(StateFailure::Key { .. }), "a reader cannot lock itself out");
    named("staging", &ann).share::<String, String>(&readers, &holder("ann")).await?;
    for (name, opened, expected) in [("production", &bob, &readers), ("preview", &eve, eve.readers())] {
        let claim = named(name, opened).claim::<String, String>(Scope::everything(), &holder("bob")).await?;
        claim.release().await?;
        assert_eq!(named(name, opened).readers().await?.as_ref(), Some(expected), "readers of {name}");
    }
    let stored = Environment { root: Path::from("shop"), ..over(memory.clone()) }.stored().await?;
    assert_eq!(stored.iter().map(AsRef::as_ref).collect::<Vec<_>>(), ["shop/preview", "shop/production", "shop/staging"]);
    Ok(())
}
