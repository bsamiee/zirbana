use core::assert_matches;
use core::error::Error;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::join_all;
use object_store::path::Path;
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use zirbana_faults::{Fault, interleaved, order, paused, sweep};
use zirbana_state::{Environment, Readers, Scope, StateFailure, StateKey, Store};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Claim, LEASE, held, objects};

// --- [FIXTURES] ------------------------------------------------------------------------

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

fn both(ann: &StateKey, bob: &StateKey) -> Result<Readers, StateFailure> { format!("{}{}", ann.readers(), bob.readers()).parse() }

async fn legible(memory: &Memory) -> Result<Vec<Path>, StateFailure> {
    let objects = memory.list(&Path::default()).await?;
    let read = join_all(objects.iter().map(async |object| Ok::<_, StateFailure>(memory.read(object).await?.map_or_default(|stored| stored.bytes)))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(objects.into_iter().zip(read).filter(|(_, bytes)| bytes.windows(13).any(|window| window == b"correct horse")).map(|(object, _)| object).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn every_reader_opens_a_sealed_file_and_nobody_else() -> Result<(), StateFailure> {
    let (ann, bob, eve) = (key()?, key()?, key()?);
    let plan = both(&ann, &bob)?.seal(b"reviewed plan")?;
    for reader in [&ann, &bob] {
        assert_eq!(reader.open(&plan)?.expose_secret(), b"reviewed plan");
    }
    assert_matches!(eve.open(&plan), Err(StateFailure::Key { .. }));
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_share_cut_at_any_effect_ends_when_the_reader_who_stays_repeats_it(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let seen_by = |key: &Arc<StateKey>, store: &Memory| Environment { key: Some(Arc::clone(key)), ..over(store.clone()) };
        seen_by(&ann, &memory).share::<String, String>(&both(&ann, &bob)?, &holder("ann")).await?;
        let claim: Claim = seen_by(&bob, &memory).claim(Scope::everything(), &holder("bob")).await?;
        claim.set("database".into(), Some("correct horse".into())).await?;
        assert_eq!(legible(&memory).await?, [], "no object holds the value in the clear");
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

#[rstest]
#[tokio::test(start_paused = true)]
async fn the_first_claim_with_a_key_seals_an_environment_that_began_without_one(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let ann = key()?;
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let sealing = |store: &Memory| Environment { key: Some(Arc::clone(&ann)), ..over(store.clone()) };
        let plain: Claim = over(memory.clone()).claim(Scope::write(["database"]), &holder("bob")).await?;
        plain.set("database".into(), Some("correct horse".into())).await?;
        let beside = sealing(&memory).claim::<String, String>(Scope::write(["app"]), &holder("ann")).await;
        assert_matches!(beside, Err(StateFailure::Held { address: Some(address), .. }) if address == "database", "{line}: a claim that writes in the clear is waited for");
        plain.release().await?;

        line.until_killed(sealing(&memory.behind(line)).claim::<String, String>(Scope::write(["app"]), &holder("ann"))).await;
        sleep(LEASE * 2).await;
        let claim: Claim = sealing(&memory).claim(Scope::write(["app"]), &holder("ann")).await?;
        claim.set("app".into(), Some("correct horse".into())).await?;
        claim.release().await?;
        assert_eq!(legible(&memory).await?, [], "{line}: nothing stays in the clear");
        assert_eq!(held(&sealing(&memory).inspect().await?.state), [("app", "correct horse"), ("database", "correct horse")], "{line}");
        assert_matches!(over(memory).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{line}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[property_test]
fn a_program_with_a_key_stores_nothing_in_the_clear_beside_one_without_and_a_move(#[strategy = order()] order: Vec<Index>) {
    let (memory, ann) = (Memory::default(), key()?);
    let (sealed, origin) = (Environment { key: Some(Arc::clone(&ann)), ..over(memory.clone()) }, over(Memory::default()));
    let writing = async |environment: Environment, address: &'static str, value: &str| {
        let claim: Claim = match environment.claim(Scope::write([address]), &holder(address)).await {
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
        writing(origin.clone(), "database", "correct horse").await?;
        let programs = [writing(sealed.clone(), "app", "correct horse").boxed_local(), writing(over(memory.clone()), "plain", "nothing").boxed_local(), moving().boxed_local()];
        interleaved(&order, programs).await.into_iter().collect::<Result<(), StateFailure>>()?;
        prop_assert_eq!(legible(&memory).await?, [], "a value of a program with a key lies in the clear");
        Ok::<_, TestCaseError>(())
    })??;
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_plain_environment_moves_to_the_readers_beside_its_destination(
    #[values(true, false)] has_key: bool,
    #[values(Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let both = both(&ann, &bob)?;
    sweep(fault, 1, async |line| {
        let (memory, plain) = (Memory::default(), over(Memory::default()));
        let named = |name: &str, key: &Arc<StateKey>, store: &Memory| Environment { key: Some(Arc::clone(key)), root: Path::from("shop").join(name), ..over(store.clone()) };
        named("staging", &ann, &memory).share::<String, String>(&both, &holder("ann")).await?;
        let claim: Claim = plain.claim(Scope::everything(), &holder("ann")).await?;
        claim.set("database".into(), Some("correct horse".into())).await?;
        claim.release().await?;

        let origin = Environment { key: has_key.then(|| Arc::clone(&ann)), ..plain };
        line.until_killed(origin.transfer::<String, String>(&named("production", &ann, &memory.behind(line)), &holder("ann"))).await;
        sleep(LEASE * 2).await;
        origin.transfer::<String, String>(&named("production", &ann, &memory), &holder("ann")).await?;
        assert_eq!(held(&named("production", &bob, &memory).inspect().await?.state), [("database", "correct horse")], "{line}: every reader beside it opens it");
        assert_eq!(legible(&memory).await?, [], "{line}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn an_environment_starts_with_the_readers_of_one_its_key_opens() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let named = |name: &str, key: &Arc<StateKey>| Environment { key: Some(Arc::clone(key)), root: Path::from("shop").join(name), ..over(memory.clone()) };
    let both = both(&ann, &bob)?;
    assert_matches!(named("staging", &ann).share::<String, String>(bob.readers(), &holder("ann")).await, Err(StateFailure::Key { .. }), "a reader cannot lock itself out");
    named("staging", &ann).share::<String, String>(&both, &holder("ann")).await?;
    for (name, opened, expected) in [("production", &bob, &both), ("preview", &eve, eve.readers())] {
        let claim: Claim = named(name, opened).claim(Scope::everything(), &holder("bob")).await?;
        claim.release().await?;
        assert_eq!(named(name, opened).readers().await?.as_ref(), Some(expected), "readers of {name}");
    }
    let stored = Environment { root: Path::from("shop"), ..over(memory.clone()) }.stored().await?;
    assert_eq!(stored.iter().map(AsRef::as_ref).collect::<Vec<_>>(), ["shop/preview", "shop/production", "shop/staging"]);
    Ok(())
}
