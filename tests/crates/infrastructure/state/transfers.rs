use core::{assert_matches, mem};

use proptest::collection::vec;
use proptest::prelude::{Strategy, prop_oneof};
use proptest::property_test;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, overtaken, paused, sweep};
use zirbana_state::{Environment, Files, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{entries, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const INITIAL: [Option<&str>; 4] = [Some("ann"), Some("bob"), None, None];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Step {
    Move([usize; 2]),
    Copy([usize; 2]),
    Write(usize),
}

#[derive(Debug, Clone)]
enum State {
    Empty,
    Active { history: Vec<usize>, value: String },
    Moved { by: usize },
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn write_web(environment: &Environment, value: &str) -> Result<(), StateFailure> {
    let claim = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    claim.set("web".to_owned(), Some(value.to_owned())).await?;
    claim.release().await
}

async fn transfer(from: &Environment, to: &Environment) -> Result<(), StateFailure> { from.transfer::<String, String>(to, &holder("ann")).await }

async fn web_value(environment: &Environment) -> Result<Option<String>, StateFailure> {
    match environment.inspect::<String, String>().await {
        Err(StateFailure::Moved { .. } | StateFailure::Arriving { .. }) => Ok(None),
        found => Ok(found?.state.get(&"web".to_owned()).cloned()),
    }
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let store = 0..INITIAL.len();
    let pair = proptest::array::uniform2(store.clone());
    vec(prop_oneof![6 => pair.clone().prop_map(Step::Move), 2 => store.prop_map(Step::Write), 1 => pair.prop_map(Step::Copy)], 1..12)
}

async fn replay(steps: Vec<Step>) -> Result<(), StateFailure> {
    let mut stores = INITIAL.map(|initial| (Memory::default(), initial.map_or(State::Empty, |value| State::Active { history: Vec::new(), value: value.to_owned() })));
    for (store, state) in &stores {
        if let State::Active { value, .. } = state {
            write_web(&over(store.clone()), value).await?;
        }
    }
    for (turn, step) in steps.into_iter().enumerate() {
        match step {
            Step::Write(at) =>
                if let Some((store, State::Active { value, .. })) = stores.get_mut(at) {
                    *value = turn.to_string();
                    write_web(&over(store.clone()), value).await?;
                },
            Step::Copy(pair) =>
                if let Ok([(origin, state @ State::Active { .. }), (store, copied @ State::Empty)]) = stores.get_disjoint_mut(pair) {
                    (*store, *copied) = (origin.copied().await?, state.clone());
                },
            Step::Move(pair) =>
                if let Ok([(origin, source), (store, destination)]) = stores.get_disjoint_mut(pair) {
                    let answer = transfer(&over(origin.clone()), &over(store.clone())).await;
                    match (&mut *source, &*destination) {
                        (State::Empty, State::Empty) => return Ok(()),
                        (State::Empty | State::Active { .. }, State::Active { .. }) => assert_matches!(answer, Err(StateFailure::Conflict { .. }), "{step:?} onto {destination:?}"),
                        (State::Active { history, .. }, State::Moved { by }) if !history.contains(by) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{step:?} stale copy"),
                        (State::Active { history, .. }, State::Empty | State::Moved { .. }) => {
                            answer?;
                            history.push(turn);
                            *destination = mem::replace(source, State::Moved { by: turn });
                        }
                        (State::Moved { by }, State::Active { history, .. }) if history.last() == Some(&*by) => answer?,
                        (State::Empty, State::Moved { .. }) | (State::Moved { .. }, _) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{step:?} from {source:?} onto {destination:?}"),
                    }
                },
        }
        for (store, state) in &stores {
            let value = if let State::Active { value, .. } = state { Some(value) } else { None };
            assert_eq!(web_value(&over(store.clone())).await?.as_ref(), value, "{state:?} after {step:?} in {stores:?}");
        }
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn retrying_an_interrupted_transfer_preserves_the_latest_write(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let [from, to] = [Memory::default(), Memory::default()];
        write_web(&over(from.clone()), "w1").await?;
        let first = line.until_killed(transfer(&over(from.behind(line)), &over(to.behind(line)))).await;
        let [from, to] = [over(from), over(to)];
        sleep(from.lease * 2).await;
        let values = [web_value(&from).await?, web_value(&to).await?];
        let writers = values.iter().flatten().count();
        assert!(writers == 1 || (writers == 0 && !matches!(first, Some(Ok(())))), "{line} left {writers} writers after {first:?}");
        for (store, _) in [&from, &to].into_iter().zip(values).filter(|(_, value)| value.is_some()) {
            write_web(store, "w2").await?;
        }
        transfer(&from, &to).await?;
        let expected = if writers == 1 { "w2" } else { "w1" };
        assert_eq!((web_value(&from).await?, web_value(&to).await?.as_deref()), (None, Some(expected)), "{line} latest write after retry");
        assert_matches!(from.claim::<String, String>(Scope::everything(), &holder("bob")).await, Err(StateFailure::Moved { .. }), "{line}");
        write_web(&to, "w3").await?;
        assert_eq!((object_count(&from).await?, object_count(&to).await?), (1, 2), "{line} source head, destination head and checkpoint");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_parent_reserves_the_destination_before_moving_its_children() -> Result<(), StateFailure> {
    let [from, occupied, to] = [Memory::default(), Memory::default(), Memory::default()].map(over);
    let child = from.partition("runs");
    write_web(&from, "release").await?;
    write_web(&child, "attempt").await?;
    write_web(&occupied, "independent").await?;
    let move_tree = async |target: &Environment| {
        let ann = holder("ann");
        let parent = from.claim::<String, String>(Scope::everything(), &ann).await?;
        parent
            .transfer(target, &ann, async |snapshot| {
                assert_eq!(entries(&snapshot), vec![("web", "release")]);
                assert_matches!(target.inspect::<String, String>().await, Err(StateFailure::Arriving { .. }));
                transfer(&child, &target.partition("runs")).await
            })
            .await
    };
    assert_matches!(move_tree(&occupied).await, Err(StateFailure::Conflict { .. }));
    assert_eq!(web_value(&child).await?.as_deref(), Some("attempt"));
    let active = child.claim::<String, String>(Scope::everything(), &holder("bob")).await?;
    assert_matches!(move_tree(&to).await, Err(StateFailure::Held { .. }));
    assert_eq!(web_value(&from).await?.as_deref(), Some("release"));
    active.release().await?;
    move_tree(&to).await?;
    assert_eq!((web_value(&to).await?.as_deref(), web_value(&to.partition("runs")).await?.as_deref()), (Some("release"), Some("attempt")));
    assert_eq!((web_value(&from).await?, web_value(&child).await?), (None, None));
    Ok(())
}

#[tokio::test]
async fn transfer_requires_exclusive_access_and_fences_previous_holders() -> Result<(), Box<dyn core::error::Error>> {
    let folder = TempDir::new()?;
    let laptop = over(Files::new(folder.path().to_owned()));
    let team = Environment { key: Some(key()?), ..over(Memory::default()) };
    write_web(&laptop, "w1").await?;
    let previous = laptop.claim::<String, String>(Scope::write(["api"]), &holder("eve")).await?;
    assert_matches!(transfer(&laptop, &team).await, Err(StateFailure::Held { holder, .. }) if holder.user == "eve");
    laptop.take_over(&Scope::everything()).await?;
    transfer(&laptop, &team).await?;
    assert_matches!(previous.set("api".to_owned(), Some("late".to_owned())).await, Err(StateFailure::Ended { .. }));
    assert!(team.readers().await?.is_some(), "a store with a key seals what arrives");
    transfer(&team, &laptop).await?;
    let back = laptop.inspect::<String, String>().await?;
    assert_eq!((entries(&back.state), back.readers), (vec![("web", "w1")], None), "a store without a key holds it in plain text");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn only_the_original_state_can_resume_an_interrupted_transfer(
    #[values(Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
    #[values(false, true)] is_older_copy: bool,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let [first, bucket] = [Memory::default(), Memory::default()];
        write_web(&over(first.clone()), "first").await?;
        let second = if is_older_copy { first.copied().await? } else { Memory::default() };
        write_web(&over(second.clone()), "second").await?;
        drop(line.until_killed(transfer(&over(first.behind(line)), &over(bucket.behind(line)))).await);
        let [first, second, bucket] = [first, second, bucket].map(over);
        sleep(first.lease * 2).await;
        let answers = [transfer(&second, &bucket).await, transfer(&first, &bucket).await];
        match answers {
            [Ok(()), Err(StateFailure::Conflict { .. })] | [Err(StateFailure::Conflict { .. }), Ok(())] => (),
            [Err(StateFailure::Arriving { holder, .. }), Ok(())] => assert_eq!(holder.user, "ann", "{line} original transfer holder"),
            other => assert_matches!(other, [Ok(()), Ok(())], "{line}"),
        }
        let mut kept = [web_value(&first).await?, web_value(&second).await?, web_value(&bucket).await?].into_iter().flatten().collect::<Vec<_>>();
        kept.sort_unstable();
        assert_eq!(kept, ["first", "second"], "{line} one copy of each state");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn transfers_preserve_one_writer_and_reject_stale_copies(#[strategy = steps()] steps: Vec<Step>) { paused(replay(steps))??; }

#[tokio::test(start_paused = true)]
async fn transfer_preserves_writes_after_takeover() -> Result<(), StateFailure> {
    for polls in 0.. {
        let [from, to] = [Memory::default(), Memory::default()].map(over);
        write_web(&from, "w1").await?;
        let taking = async {
            from.take_over(&Scope::everything()).await?;
            write_web(&from, "w2").await
        };
        let (_, taken, is_moved) = overtaken(polls, transfer(&from, &to), taking).await;
        transfer(&from, &to).await?;
        let expected = if taken.is_ok() { "w2" } else { "w1" };
        assert_eq!((web_value(&to).await?.as_deref(), web_value(&from).await?), (Some(expected), None), "taken over after {polls} polls");
        if is_moved {
            break;
        }
    }
    Ok(())
}
