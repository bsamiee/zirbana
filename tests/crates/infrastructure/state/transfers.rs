use core::assert_matches;
use std::sync::Arc;

use futures::FutureExt;
use proptest::collection::vec;
use proptest::prelude::{Strategy, any, prop_assert_eq, prop_oneof};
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

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Step {
    Move { from: usize, to: usize },
    Copy { from: usize, to: usize },
    Write { at: usize },
}

#[derive(Debug, Clone)]
enum Place {
    Empty,
    Live { moves: Vec<usize>, value: String },
    Left { by: usize },
}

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

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let pair = (0_usize..4, 0_usize..4);
    vec(prop_oneof![6 => pair.clone().prop_map(|(from, to)| Step::Move { from, to }), 2 => (0_usize..4).prop_map(|at| Step::Write { at }), 1 => pair.prop_map(|(from, to)| Step::Copy { from, to })], 1..12)
}

async fn follows(steps: Vec<Step>) -> Result<(), StateFailure> {
    let mut places = ["ann", "bob"].map(|value| Place::Live { moves: Vec::new(), value: value.to_owned() }).into_iter().chain([Place::Empty, Place::Empty]).map(|place| (Memory::default(), place)).collect::<Vec<_>>();
    for (store, place) in &places {
        if let Place::Live { value, .. } = place {
            written(&over(store.clone()), value).await?;
        }
    }
    for (turn, step) in steps.into_iter().enumerate() {
        match step {
            Step::Write { at } =>
                if let Some((store, Place::Live { value, .. })) = places.get_mut(at) {
                    *value = turn.to_string();
                    written(&over(store.clone()), value).await?;
                },
            Step::Copy { from, to } =>
                if let Ok([(origin, place @ Place::Live { .. }), (store, copied @ Place::Empty)]) = places.get_disjoint_mut([from, to]) {
                    (*store, *copied) = (origin.copied().await?, place.clone());
                },
            Step::Move { from, to } =>
                if let Ok([(origin, left), (store, place)]) = places.get_disjoint_mut([from, to]) {
                    let answer = moved(&over(origin.clone()), &over(store.clone())).await;
                    match (&*left, &*place) {
                        (Place::Empty, Place::Empty) => return Ok(()),
                        (Place::Empty, Place::Left { .. }) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{step:?} from {left:?} onto {place:?}"),
                        (Place::Empty | Place::Live { .. }, Place::Live { .. }) => assert_matches!(answer, Err(StateFailure::Conflict { .. }), "{step:?} onto {place:?}"),
                        (Place::Live { moves, .. }, Place::Left { by }) if !moves.contains(by) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{step:?} from {left:?} onto {place:?}"),
                        (Place::Live { moves, value }, Place::Empty | Place::Left { .. }) => {
                            answer?;
                            *place = Place::Live { moves: moves.iter().copied().chain([turn]).collect(), value: value.clone() };
                            *left = Place::Left { by: turn };
                        }
                        (Place::Left { by }, Place::Live { moves, .. }) if moves.last() == Some(by) => answer?,
                        (Place::Left { .. }, _) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{step:?} from {left:?} onto {place:?}"),
                    }
                },
        }
        for (store, place) in &places {
            let value = if let Place::Live { value, .. } = place { Some(value) } else { None };
            assert_eq!(standing(&over(store.clone())).await?.as_ref(), value, "{place:?} after {step:?} beside {places:?}");
        }
    }
    Ok(())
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

#[rstest]
#[tokio::test(start_paused = true)]
async fn two_computers_that_move_to_one_store_never_lose_a_state(#[values(Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let [first, second, bucket] = [Memory::default(), Memory::default(), Memory::default()];
        written(&over(first.clone()), "first").await?;
        written(&over(second.clone()), "second").await?;
        drop(line.until_killed(moved(&over(first.behind(line)), &over(bucket.behind(line)))).await);
        sleep(LEASE * 2).await;
        let [first, second, bucket] = [first, second, bucket].map(over);
        let answers = [moved(&second, &bucket).await, moved(&first, &bucket).await];
        assert_matches!(answers, [Ok(()), Err(StateFailure::Conflict { .. })] | [Err(StateFailure::Arriving { .. } | StateFailure::Conflict { .. }), Ok(())], "{line}");
        let mut kept = [standing(&first).await?, standing(&second).await?, standing(&bucket).await?].into_iter().flatten().collect::<Vec<_>>();
        kept.sort_unstable();
        assert_eq!(kept, ["first", "second"], "{line}: each state stands in one store");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn a_state_lives_in_one_store_whatever_moves_and_a_store_it_left_takes_nothing_older(#[strategy = steps()] steps: Vec<Step>) { drawn(follows(steps))??; }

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
        let dying = |held: &Arc<InMemory>| over(Dying { held: Arc::clone(held), left: Arc::clone(&left) });
        let is_done = dying(&first).transfer::<String, String>(&dying(&target), &holder("ann")).await.is_ok() && left.load(Ordering::Relaxed) > 0;
        origin.take_over(&Scope::everything()).await?;
        let to = over(Arc::clone(&target));
        if matches!(to.inspect::<String, String>().await, Err(StateFailure::Arriving { .. })) {
            arriving += 1;
            assert_matches!(second.transfer::<String, String>(&to, &holder("bob")).await, Err(StateFailure::Arriving { holder, .. }) if holder.user == "ann");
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
