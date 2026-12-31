use core::{assert_matches, error::Error, mem, pin::pin};
use std::sync::Arc;

use futures::{FutureExt, future::OptionFuture};
use proptest::collection::vec;
use proptest::prelude::{Strategy, prop_oneof};
use proptest::{prelude::prop_assert_eq, property_test, test_runner::TestCaseError};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Fault, Pause, Schedule, SweepError, Unreached, block_on_paused, preempt_after, sweep};
use zirbana_state::{Blob, Document, Files, Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const INITIAL: [Option<&str>; 4] = [Some("ann"), Some("bob"), None, None];

const TREE: [Option<&str>; 4] = [Some("release"), Some("queue"), Some("attempt"), Some("dark")];

const EDITED: [Option<&str>; 4] = [Some("later release"), Some("later queue"), Some("attempt"), Some("light")];

const ARCHIVE: &[u8] = b"a working tree";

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

async fn write_web(environment: &Partition, value: &str) -> Result<(), StateFailure> {
    let claim = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    claim.set("web".to_owned(), Some(value.to_owned())).await?;
    claim.release().await
}

async fn transfer(from: &Partition, to: &Partition) -> Result<(), StateFailure> { from.transfer(to, &holder("ann"), &[]).await }

async fn web_value(environment: &Partition) -> Result<Option<String>, StateFailure> {
    match environment.inspect::<String, String>().await {
        Err(StateFailure::Moved { .. } | StateFailure::Arriving { .. }) => Ok(None),
        found => Ok(found?.state.get(&"web".to_owned()).cloned()),
    }
}

fn theme(root: &Partition) -> Document<String> { root.child("views").document("theme") }

async fn choose(theme: &Document<String>, value: &str) -> Result<(), StateFailure> { theme.revise(|_| Ok((value.to_owned(), ()))).await }

async fn plant(root: &Partition) -> Result<Blob, StateFailure> {
    let runs = root.child("runs");
    write_web(root, "release").await?;
    write_web(&runs, "queue").await?;
    write_web(&runs.child("1"), "attempt").await?;
    choose(&theme(root), "dark").await?;
    let claim = root.claim::<String, String>(Scope::write(["archive"]), &holder("ann")).await?;
    let archive = claim.attach(&"archive".to_owned(), ARCHIVE.to_vec()).await?;
    claim.release().await.map(|()| archive)
}

async fn edit(root: &Partition) -> Result<(), StateFailure> {
    write_web(root, "later release").await?;
    write_web(&root.child("runs"), "later queue").await?;
    choose(&theme(root), "light").await?;
    choose(&root.document("first"), "written later").await?;
    root.child("runs").document::<u8>("notice").remove().await
}

async fn tree(root: &Partition) -> Result<[Option<String>; 4], StateFailure> {
    let runs = root.child("runs");
    let theme = match theme(root).read().await {
        Err(StateFailure::Moved { .. }) => None,
        theme => theme?,
    };
    Ok([web_value(root).await?, web_value(&runs).await?, web_value(&runs.child("1")).await?, theme])
}

async fn moved(partition: &Partition) -> bool { matches!(partition.location().await, Err(StateFailure::Moved { .. })) }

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
        let states = stores.each_ref().map(|(_, state)| state);
        for (store, state) in &stores {
            let value = if let State::Active { value, .. } = state { Some(value) } else { None };
            assert_eq!(web_value(&over(store.clone())).await?.as_ref(), value, "{state:?} after {step:?} in {states:?}");
        }
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_tree_goes_on_as_a_whole_until_its_root_has_left_and_arrives_when_the_move_is_repeated(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
    #[values(true, false)] is_edited: bool,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let stores = [Memory::default(), Memory::default()];
        let [from, to] = stores.clone().map(over);
        let archive = plant(&from).await?;
        let notice = from.child("runs").document::<u8>("notice");
        notice.revise(|_| Ok::<_, StateFailure>((1, ()))).await?;
        let [origin, destination] = stores.map(|store| over(store.behind(point)));
        let first = point.run(transfer(&origin, &destination)).await;
        sleep(from.lease * 2).await;
        let (was_moved, has_arrived) = (moved(&from).await, web_value(&to).await?.is_some());
        assert!(has_arrived || !matches!(first, Some(Ok(()))), "{point} ended with {first:?}");
        if was_moved {
            assert_matches!(notice.read().await, Err(StateFailure::Moved { .. }) | Ok(Some(1)), "{point}");
        } else {
            assert_eq!((tree(&from).await?.each_ref().map(Option::as_deref), has_arrived), (TREE, false), "{point} everything stands where it was, and there alone");
        }
        let edited = [(&from, !was_moved), (&to, has_arrived)].into_iter().find(|(_, serves)| is_edited && *serves).map(|(root, _)| root);
        OptionFuture::from(edited.map(edit)).await.transpose()?;
        transfer(&from, &to).await?;
        assert_eq!(tree(&to).await?.each_ref().map(Option::as_deref), if edited.is_some() { EDITED } else { TREE }, "{point}");
        assert_eq!((tree(&from).await?, object_count(&from).await?), ([const { None }; 4], 5), "{point} one mark for each partition and document");
        assert_matches!(from.claim::<String, String>(Scope::everything(), &holder("bob")).await, Err(StateFailure::Moved { .. }), "{point}");
        let runs = to.child("runs");
        let notices = (runs.document::<u8>("notice").read().await?, runs.documents::<u8>().await?.contains_key("notice"));
        assert_eq!(notices, (edited.is_none().then_some(1), edited.is_none()), "{point} a removed value stays away and leaves nothing behind");
        assert_eq!((to.document::<String>("first").read().await?.is_some(), to.open(&archive).await?.as_slice()), (edited.is_some(), ARCHIVE), "{point}");
        for place in [&to, &runs, &runs.child("1")] {
            write_web(place, "last").await?;
        }
        choose(&theme(&to), "dim").await?;
        assert_eq!((theme(&to).read().await?.as_deref(), object_count(&to).await?), (Some("dim"), 9), "{point} three heads with checkpoints, two documents and the archive");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_refused_move_leaves_the_whole_tree_in_place() -> Result<(), StateFailure> {
    let [from, occupied, to] = [Memory::default(), Memory::default(), Memory::default()].map(over);
    plant(&from).await?;
    write_web(&occupied.child("runs"), "independent").await?;
    assert_matches!(transfer(&from, &occupied).await, Err(StateFailure::Conflict { .. }));
    let claim = from.child("runs").claim::<String, String>(Scope::write(["api"]), &holder("bob")).await?;
    assert_matches!(transfer(&from, &to).await, Err(StateFailure::Held { partition, holder, .. }) if partition == "runs" && holder.user == "bob");
    assert_eq!((tree(&from).await?.each_ref().map(Option::as_deref), object_count(&to).await?), (TREE, 0), "while bob writes to a child");
    claim.set("api".to_owned(), Some("later".to_owned())).await?;
    claim.release().await?;
    transfer(&from, &to).await?;
    assert_eq!(tree(&to).await?.each_ref().map(Option::as_deref), TREE);
    Ok(())
}

#[property_test]
fn nothing_written_during_a_move_stays_behind(schedule: Schedule) {
    let [from, to] = [Memory::default(), Memory::default()].map(over);
    block_on_paused(async {
        write_web(&from, "release").await?;
        let (child, chosen) = (from.child("late"), theme(&from));
        let programs = [transfer(&from, &to).boxed_local(), write_web(&child, "late").boxed_local(), choose(&chosen, "dark").boxed_local()];
        let answers = schedule.run(programs).await;
        transfer(&from, &to).await?;
        let arrived = [web_value(&to.child("late")).await?.is_some(), theme(&to).read().await?.is_some()];
        prop_assert_eq!(arrived.to_vec(), answers.iter().skip(1).map(Result::is_ok).collect::<Vec<_>>(), "{:?}", answers);
        Ok::<_, TestCaseError>(())
    })??;
}

#[tokio::test]
async fn a_move_ends_the_claims_it_may_displace_and_no_other() -> Result<(), StateFailure> {
    let [from, to] = [Memory::default(), Memory::default()].map(over);
    plant(&from).await?;
    let (ann, runs) = (holder("ann"), from.child("runs"));
    let displaced = [from.clone(), runs.clone()];
    let claims = [from.claim::<String, String>(Scope::everything(), &ann).await?, runs.claim(Scope::everything(), &holder("bob")).await?];
    let attempt = runs.child("1").claim::<String, String>(Scope::everything(), &ann).await?;
    assert_matches!(from.transfer(&to, &ann, &displaced).await, Err(StateFailure::Held { partition, .. }) if partition == "1");
    let [_, queue] = &claims;
    queue.set("web".to_owned(), Some("later queue".to_owned())).await?;
    attempt.release().await?;
    from.transfer(&to, &ann, &displaced).await?;
    for claim in &claims {
        assert_matches!(claim.set("web".to_owned(), Some("late".to_owned())).await, Err(StateFailure::Ended { .. }), "{}", claim.partition());
    }
    assert_eq!(tree(&to).await?.each_ref().map(Option::as_deref), [Some("release"), Some("later queue"), Some("attempt"), Some("dark")]);
    Ok(())
}

#[rstest]
#[case::another_value_at_the_old_place(Some("light"), false)]
#[case::a_removal_at_the_old_place(None, false)]
#[case::another_value_at_the_new_place(Some("light"), true)]
#[tokio::test(start_paused = true)]
async fn a_slow_program_takes_back_no_change_made_while_another_finished_its_move(#[case] change: Option<&str>, #[case] has_slept: bool) -> Result<(), SweepError<StateFailure>> {
    Pause::before_each(1, async |pause| {
        let stores = [Memory::default(), Memory::default()];
        let [from, to] = stores.clone().map(over);
        let (archive, point) = (plant(&from).await?, Arc::clone(&pause.point));
        let [origin, destination] = stores.map(|store| over(store.behind(&point)));
        let mut slow = pin!(transfer(&origin, &destination));
        let paused = match pause.during(slow.as_mut()).await {
            Ok(paused) => paused,
            Err(Unreached { output, .. }) => return output,
        };
        OptionFuture::from(has_slept.then(|| sleep(from.lease * 2))).await;
        for root in [&from, &to] {
            root.take_over(&Scope::everything()).await?;
        }
        let changing = async |root: &Partition| match change {
            Some(value) => choose(&theme(root), value).await,
            None => theme(root).remove().await,
        };
        let changed = if has_slept {
            transfer(&from, &to).await?;
            Ok(changing(&to).await?)
        } else {
            let changed = changing(&from).await;
            transfer(&from, &to).await.map(|()| changed)?
        };
        write_web(&to.child("runs"), "later queue").await?;
        let later = to.child("later");
        let claim = later.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
        let input = claim.attach(&"run".to_owned(), ARCHIVE.to_vec()).await?;
        claim.release().await?;
        paused.resume();
        drop(slow.await);
        let expected = [Some("release"), Some("later queue"), Some("attempt"), if changed.is_ok() { change } else { Some("dark") }];
        assert_eq!(tree(&to).await?.each_ref().map(Option::as_deref), expected, "{point} with an answer of {changed:?}");
        assert_eq!([to.open(&archive).await?, later.open(&input).await?], [ARCHIVE, ARCHIVE], "{point} and a partition with a blob alone, which began at the new place");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_document_removed_at_the_new_place_can_begin_again_once_the_state_returned() -> Result<(), StateFailure> {
    let [first, second] = [Memory::default(), Memory::default()].map(over);
    plant(&first).await?;
    transfer(&first, &second).await?;
    theme(&second).remove().await?;
    transfer(&second, &first).await?;
    assert_eq!((theme(&first).read().await?, first.child("views").documents::<String>().await?.len()), (None, 0));
    choose(&theme(&first), "light").await?;
    assert_eq!(theme(&first).read().await?.as_deref(), Some("light"));
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_partition_emptied_between_two_attempts_of_a_move_leaves_nothing_at_either_place(#[values(Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let stores = [Memory::default(), Memory::default()];
        let [from, to] = stores.clone().map(over);
        write_web(&from, "release").await?;
        let runs = from.child("runs").claim::<String, String>(Scope::everything(), &holder("ann")).await?;
        let input = runs.attach(&"web".to_owned(), b"input".to_vec()).await?;
        runs.set("web".to_owned(), Some("secret".to_owned())).await?;
        runs.release().await?;
        let [origin, destination] = stores.map(|store| over(store.behind(point)));
        point.run(transfer(&origin, &destination)).await;
        sleep(from.lease * 2).await;
        let is_emptied = match from.child("runs").claim::<String, String>(Scope::everything(), &holder("bob")).await {
            Err(StateFailure::Moved { .. }) => false,
            claim => claim?.reset().await.map(|()| true)?,
        };
        transfer(&from, &to).await?;
        let [left, arrived] = [&from, &to].map(|root| root.child("runs"));
        if is_emptied {
            assert_eq!([object_count(&left).await?, object_count(&arrived).await?], [0, 0], "{point} neither head nor value nor blob");
        } else {
            assert_eq!((web_value(&arrived).await?.as_deref(), arrived.open(&input).await?), (Some("secret"), b"input".to_vec()), "{point} it had left before");
        }
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn the_key_of_the_destination_decides_whether_a_tree_is_sealed() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let laptop = over(Files::new(folder.path().to_owned()));
    let team = Partition { key: Some(key()?), ..over(Memory::default()) };
    plant(&laptop).await?;
    transfer(&laptop, &team).await?;
    assert_eq!(tree(&team).await?.each_ref().map(Option::as_deref), TREE);
    let stranger = Partition { key: None, ..team.clone() };
    for place in [stranger.clone(), stranger.child("runs"), stranger.child("runs").child("1")] {
        assert_matches!(web_value(&place).await, Err(StateFailure::Key { .. }), "{place}");
    }
    assert_matches!(theme(&stranger).read().await, Err(StateFailure::Key { .. }));
    transfer(&team, &laptop).await?;
    assert_eq!((tree(&laptop).await?.each_ref().map(Option::as_deref), laptop.inspect::<String, String>().await?.readers), (TREE, None), "back in plain text");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn only_the_original_state_can_resume_an_interrupted_transfer(#[values(Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let [first, bucket] = [Memory::default(), Memory::default()];
        write_web(&over(first.clone()), "first").await?;
        let second = first.copied().await?;
        write_web(&over(second.clone()), "second").await?;
        drop(point.run(transfer(&over(first.behind(point)), &over(bucket.behind(point)))).await);
        let [first, second, bucket] = [first, second, bucket].map(over);
        sleep(first.lease * 2).await;
        let answers = [transfer(&second, &bucket).await, transfer(&first, &bucket).await];
        assert_matches!(&answers, [Ok(()), Err(StateFailure::Conflict { .. })] | [Err(StateFailure::Conflict { .. } | StateFailure::Arriving { .. }), Ok(())], "{point}");
        let mut kept = [web_value(&first).await?, web_value(&second).await?, web_value(&bucket).await?].into_iter().flatten().collect::<Vec<_>>();
        kept.sort_unstable();
        assert_eq!(kept, ["first", "second"], "{point} one copy of each state");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn transfers_preserve_one_writer_and_reject_stale_copies(#[strategy = steps()] steps: Vec<Step>) { block_on_paused(replay(steps))??; }

#[tokio::test(start_paused = true)]
async fn transfer_preserves_writes_after_takeover() -> Result<(), StateFailure> {
    for polls in 0.. {
        let [from, to] = [Memory::default(), Memory::default()].map(over);
        write_web(&from, "w1").await?;
        let taking = async {
            from.take_over(&Scope::everything()).await?;
            write_web(&from, "w2").await
        };
        let (_, taken, is_moved) = preempt_after(polls, transfer(&from, &to), taking).await;
        transfer(&from, &to).await?;
        let expected = if taken.is_ok() { "w2" } else { "w1" };
        assert_eq!((web_value(&to).await?.as_deref(), web_value(&from).await?), (Some(expected), None), "taken over after {polls} polls");
        if is_moved {
            break;
        }
    }
    Ok(())
}
