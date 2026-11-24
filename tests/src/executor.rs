//! The order and the bound under which the executor carries out the steps of a plan of `local`, through a change of the test's own, with no Docker.
//!
//! Written from decisions [399] and [428] of `DESIGN.md` section 16 and rule [10] of `STANDARD.md` section 02. The interface these tests call, in
//! `zirbana_executor`:
//! - `applied(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>>`: each step of
//!   `steps` carried out after the one before it ends, at most `bound` of its changes at once and each run to its end, and a step with a failure
//!   ending the apply with each failure of each change of that step
//!
//! Each change of these cases is a removal by name: it marks its start, yields to the runtime once, so every other change its step runs at once
//! starts before it ends, marks its end, and fails naming itself where its name begins with `failing-`, and twice where it begins with `twice-`, as
//! a probe and the removal of its helper both fail. No line orders the changes of one step, so a case reads their marks and failures as sets.
//!
//! What a real daemon settles, a pull, a create, or a removal carried out, is a live case of `live-tests/tests/apply_brings_docker_to_local.rs`.

use core::cell::RefCell;
use core::num::{NonZero, TryFromIntError};

use nonempty_collections::nev;
use rstest::rstest;
use zirbana_executor::applied;
use zirbana_planner::docker::{Change, Steps};

/// Whether a change started or ended.
#[derive(PartialEq, Eq)]
enum Edge {
    Began,
    Ended,
}

/// A removal of each name, in its order.
fn removals(names: &[&str]) -> Vec<Change> { names.iter().map(|name| Change::Remove { name: (*name).to_owned() }).collect() }

/// Carries out `steps` under `bound`, returning the failures the apply returned, each by the name a change removes or by none for a change that is
/// no removal, sorted, and each change's mark of its start and of its end in the order the marks were made.
async fn applying(bound: usize, steps: Steps) -> Result<(Vec<Option<String>>, Vec<(Edge, String)>), TryFromIntError> {
    let marks = RefCell::new(Vec::new());
    let changed = async |change: Change| {
        let Change::Remove { name } = change else { return Err(nev![None]) };
        marks.borrow_mut().push((Edge::Began, name.clone()));
        tokio::task::yield_now().await;
        marks.borrow_mut().push((Edge::Ended, name.clone()));
        match name.split_once('-').map(|(fate, _)| fate) {
            Some("failing") => Err(nev![Some(name)]),
            Some("twice") => Err(nev![Some(format!("{name} again")), Some(name)]),
            Some(_) | None => Ok(()),
        }
    };
    let mut failures = applied(changed, NonZero::try_from(bound)?, steps).await.err().into_iter().flatten().collect::<Vec<_>>();
    failures.sort();
    Ok((failures, marks.into_inner()))
}

#[rstest]
// A bound of one runs the changes of a step in turn, each ending before the next starts.
#[case::one_at_a_time(1, &["a", "b", "c"], 1)]
#[case::two_of_five(2, &["a", "b", "c", "d", "e"], 2)]
#[case::bound_reached_exactly(3, &["a", "b", "c"], 3)]
#[case::bound_past_the_step(4, &["a", "b"], 2)]
#[case::empty_step(2, &[], 0)]
#[tokio::test]
async fn changes_of_a_step_run_at_once_up_to_the_bound_and_never_past_it(#[case] bound: usize, #[case] names: &[&str], #[case] peak: usize) -> Result<(), TryFromIntError> {
    let (failures, marks) = applying(bound, Steps { wanted: removals(names), ..Steps::default() }).await?;
    let open = marks.iter().scan(0_usize, |open, (edge, _)| {
        *open = match edge {
            Edge::Began => *open + 1,
            Edge::Ended => *open - 1,
        };
        Some(*open)
    });
    // STANDARD 02[10]: every concurrent call takes its bound from its caller, and a step runs as many changes at once as its bound lets.
    assert_eq!(open.max().unwrap_or_default(), peak, "most changes running at once, {} changes under a bound of {bound}", names.len());
    assert_eq!((failures, marks.len()), (vec![], 2 * names.len()), "each change of the step runs to its end, under a bound of {bound}");
    Ok(())
}

#[tokio::test]
async fn each_step_starts_once_the_one_before_it_ends() -> Result<(), TryFromIntError> {
    let steps = Steps { prepared: removals(&["prepared-1", "prepared-2"]), wanted: removals(&["wanted-1", "wanted-2"]), cleared: removals(&["cleared-1"]) };
    let (failures, marks) = applying(4, steps).await?;
    assert_eq!(failures, [], "no change of the plan fails");
    let order = marks.iter().map(|(_, name)| name.split_once('-').map_or(name.as_str(), |(step, _)| step)).collect::<Vec<_>>();
    // DESIGN [399]: one apply frees names and creates the network, then creates, recreates, and updates, then removes the network, with room for
    // every change at once.
    assert_eq!(order, ["prepared", "prepared", "prepared", "prepared", "wanted", "wanted", "wanted", "wanted", "cleared", "cleared"], "the step of each mark");
    Ok(())
}

#[rstest]
#[case::first_step_one_at_a_time(
    1,
    Steps { prepared: removals(&["failing-pull", "network", "failing-orphan"]), wanted: removals(&["search"]), cleared: removals(&["bridge"]) },
    &["failing-orphan", "failing-pull"],
    &["failing-orphan", "failing-pull", "network"]
)]
#[case::first_step_at_once(
    3,
    Steps { prepared: removals(&["failing-pull", "network", "failing-orphan"]), wanted: removals(&["search"]), cleared: removals(&["bridge"]) },
    &["failing-orphan", "failing-pull"],
    &["failing-orphan", "failing-pull", "network"]
)]
#[case::second_step(
    2,
    Steps { prepared: removals(&["network"]), wanted: removals(&["search", "failing-cache"]), cleared: removals(&["bridge"]) },
    &["failing-cache"],
    &["failing-cache", "network", "search"]
)]
#[case::last_step(
    2,
    Steps { prepared: removals(&["network"]), wanted: removals(&["search"]), cleared: removals(&["failing-bridge", "bridge"]) },
    &["failing-bridge"],
    &["bridge", "failing-bridge", "network", "search"]
)]
#[case::change_failing_twice(
    2,
    Steps { prepared: removals(&["twice-pull", "network"]), wanted: removals(&["search"]), cleared: removals(&["bridge"]) },
    &["twice-pull", "twice-pull again"],
    &["network", "twice-pull"]
)]
#[tokio::test]
async fn failed_step_ends_the_apply_with_each_of_its_failures_and_no_later_step_runs(
    #[case] bound: usize,
    #[case] steps: Steps,
    #[case] failed: &[&str],
    #[case] ran: &[&str],
) -> Result<(), TryFromIntError> {
    let (failures, marks) = applying(bound, steps).await?;
    let mut ended = marks.iter().filter(|(edge, _)| *edge == Edge::Ended).map(|(_, name)| name.as_str()).collect::<Vec<_>>();
    ended.sort_unstable();
    // DESIGN [428]: the executor orders the changes, and a step left undone leaves no later step to run over it.
    assert_eq!(failures, failed.iter().map(|name| Some((*name).to_owned())).collect::<Vec<_>>(), "each failure of the failed step, under a bound of {bound}");
    assert_eq!(ended, ran, "every change of the failed step runs to its end and none after it, under a bound of {bound}");
    Ok(())
}
