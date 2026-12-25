use core::assert_matches;
use std::sync::Arc;

use futures::FutureExt;
use proptest::collection::vec;
use proptest::prelude::{any, prop_assert_eq};
use proptest::property_test;
use proptest::sample::Index;
use rstest::rstest;
use secrecy::ExposeSecret;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, interleaved, sweep};
use zirbana_state::{Environment, Files, Scope, StateFailure, StateKey};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Claim, LEASE, drawn, held, objects};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn written(environment: &Environment, value: &str) -> Result<(), StateFailure> {
    let claim: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
    claim.set("web".to_owned(), Some(value.to_owned())).await?;
    claim.release().await
}

async fn moved(from: &Environment, to: &Environment) -> Result<(), StateFailure> { from.transfer::<String, String>(to, &holder("ann")).await }

async fn standing(environment: &Environment) -> Result<Option<String>, StateFailure> {
    match environment.inspect::<String, String>().await {
        Err(StateFailure::Moved { .. } | StateFailure::Arriving { .. }) => Ok(None),
        found => Ok(found?.state.get(&"web".to_owned()).cloned()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_move_cut_at_any_effect_leaves_one_writer_and_ends_when_repeated(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::DroppedBefore, Fault::DroppedAfter, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let [from, to] = [Memory::default(), Memory::default()];
        written(&over(from.clone()), "w1").await?;
        let first = line.until_killed(moved(&over(from.behind(line)), &over(to.behind(line)))).await;
        let [from, to] = [over(from), over(to)];
        sleep(LEASE * 2).await;
        let writers = [standing(&from).await?, standing(&to).await?].into_iter().flatten().count();
        assert!(writers <= 1 && (writers == 1 || !matches!(first, Some(Ok(())))), "{line}: {writers} stores hold the state after {first:?}");
        for store in [&from, &to] {
            if standing(store).await?.is_some() {
                written(store, "w2").await?;
            }
        }
        moved(&from, &to).await?;
        let expected = if writers == 1 { "w2" } else { "w1" };
        assert_eq!((standing(&from).await?, standing(&to).await?.as_deref()), (None, Some(expected)), "{line}: the repeated move carries what was written since");
        assert_matches!(from.claim::<String, String>(Scope::everything(), &holder("bob")).await, Err(StateFailure::Moved { .. }), "{line}");
        written(&to, "w3").await?;
        assert_eq!((objects(&from).await?, objects(&to).await?), (1, 2), "{line}: the origin keeps its head, and the destination a head and one checkpoint");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_move_waits_for_every_claim_and_keeps_an_earlier_holder_fenced() -> Result<(), Box<dyn core::error::Error>> {
    let folder = TempDir::new()?;
    let laptop = over(Files::new(folder.path().to_owned()));
    let team = Environment { key: Some(Arc::new(StateKey::generate().expose_secret().parse()?)), ..over(Memory::default()) };
    written(&laptop, "w1").await?;
    let paused: Claim = laptop.claim(Scope::write(["api"]), &holder("eve")).await?;
    assert_matches!(moved(&laptop, &team).await, Err(StateFailure::Held { holder, .. }) if holder.user == "eve");
    laptop.take_over(&Scope::everything()).await?;
    moved(&laptop, &team).await?;
    assert_matches!(paused.set("api".to_owned(), Some("late".to_owned())).await, Err(StateFailure::Ended { .. }));
    assert!(team.readers().await?.is_some(), "a store with a key seals what arrives");
    moved(&team, &laptop).await?;
    let back = laptop.inspect::<String, String>().await?;
    assert_eq!((held(&back.state), back.readers), (vec![("web", "w1")], None), "a store without a key holds it in plain text");
    Ok(())
}

#[property_test]
fn a_move_taken_over_at_any_moment_neither_loses_nor_reopens_the_state(#[strategy = vec(any::<Index>(), 0..200)] order: Vec<Index>) {
    let [stands, left] = drawn(async {
        let [from, to] = [Memory::default(), Memory::default()].map(over);
        written(&from, "w1").await?;
        let taking = async {
            from.take_over(&Scope::everything()).await?;
            moved(&from, &to).await
        };
        interleaved(&order, [moved(&from, &to).boxed_local(), taking.boxed_local()]).await;
        moved(&from, &to).await?;
        Ok::<_, StateFailure>([standing(&to).await?, standing(&from).await?])
    })??;
    prop_assert_eq!([stands.as_deref(), left.as_deref()], [Some("w1"), None]);
}
