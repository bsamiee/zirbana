use core::assert_matches;
use std::sync::Arc;

use proptest::collection::vec;
use proptest::prelude::{Strategy, prop_oneof};
use proptest::property_test;
use rstest::rstest;
use secrecy::ExposeSecret;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, overtaken, paused, sweep};
use zirbana_state::{Environment, Files, Scope, StateFailure, StateKey};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Claim, LEASE, held, objects};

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
    vec(
        prop_oneof![6 => pair.clone().prop_map(|(from, to)| Step::Move { from, to }), 2 => (0_usize..4).prop_map(|at| Step::Write { at }), 1 => pair.prop_map(|(from, to)| Step::Copy { from, to })],
        1..12,
    )
}

async fn follows(steps: Vec<Step>) -> Result<(), StateFailure> {
    let mut places = ["ann", "bob"]
        .map(|value| Place::Live { moves: Vec::new(), value: value.to_owned() })
        .into_iter()
        .chain([Place::Empty, Place::Empty])
        .map(|place| (Memory::default(), place))
        .collect::<Vec<_>>();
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
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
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
async fn a_half_done_move_is_finished_by_its_own_state_alone(
    #[values(Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
    #[values(false, true)] is_older_copy: bool,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let [first, bucket] = [Memory::default(), Memory::default()];
        written(&over(first.clone()), "first").await?;
        let second = if is_older_copy { first.copied().await? } else { Memory::default() };
        written(&over(second.clone()), "second").await?;
        drop(line.until_killed(moved(&over(first.behind(line)), &over(bucket.behind(line)))).await);
        sleep(LEASE * 2).await;
        let [first, second, bucket] = [first, second, bucket].map(over);
        let answers = [moved(&second, &bucket).await, moved(&first, &bucket).await];
        match answers {
            [Ok(()), Err(StateFailure::Conflict { .. })] | [Err(StateFailure::Conflict { .. }), Ok(())] => (),
            [Err(StateFailure::Arriving { holder, .. }), Ok(())] => assert_eq!(holder.user, "ann", "{line}: the refusal names who began the move"),
            other => assert_matches!(other, [Ok(()), Ok(())], "{line}"),
        }
        let mut kept = [standing(&first).await?, standing(&second).await?, standing(&bucket).await?].into_iter().flatten().collect::<Vec<_>>();
        kept.sort_unstable();
        assert_eq!(kept, ["first", "second"], "{line}: each state stands in one store");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn a_state_lives_in_one_store_whatever_moves_and_a_store_it_left_takes_nothing_older(#[strategy = steps()] steps: Vec<Step>) { paused(follows(steps))??; }

#[tokio::test(start_paused = true)]
async fn a_move_taken_over_at_any_moment_loses_no_write_of_the_next_holder() -> Result<(), StateFailure> {
    for polls in 0.. {
        let [from, to] = [Memory::default(), Memory::default()].map(over);
        written(&from, "w1").await?;
        let taking = async {
            from.take_over(&Scope::everything()).await?;
            written(&from, "w2").await
        };
        let (_, taken, is_moved) = overtaken(polls, moved(&from, &to), taking).await;
        moved(&from, &to).await?;
        let expected = if taken.is_ok() { "w2" } else { "w1" };
        assert_eq!((standing(&to).await?.as_deref(), standing(&from).await?), (Some(expected), None), "taken over after {polls} polls");
        if is_moved {
            break;
        }
    }
    Ok(())
}
