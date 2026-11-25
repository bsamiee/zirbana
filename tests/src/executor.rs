//! The order and the bound under which the executor carries out the steps of a plan of `local`, through a change of the test's own, with no Docker.
//!
//! Written from decisions [399], [428], and [460] of `DESIGN.md` section 16 and rule [10] of `STANDARD.md` section 02. The interface these tests call, in
//! `zirbana_executor`:
//! - `applied(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>>`: each step of
//!   `steps` carried out after the one before it ends, at most `bound` of its changes at once and each run to its end, and a step with a failure
//!   ending the apply with each failure of each change of that step
//!
//! Each change of these cases is a removal by name: it marks its start, yields to the runtime once, so every other change its step runs at once
//! starts before it ends, marks its end, and fails with each failure a case pairs with its name, as a probe and the removal of its helper both
//! fail. No line orders the changes of one step, so a case reads their marks and failures as sets.
//!
//! What a real daemon settles, a pull, a create, or a removal carried out, is a live case of `live-tests/tests/apply_brings_docker_to_local.rs`.

use core::cell::RefCell;
use core::num::NonZero;

use nonempty_collections::NEVec;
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

/// Carries out `steps` under `bound`, each removal failing with each failure `faults` pairs with its name, returning the failures the apply
/// returned, sorted, and each change's mark of its start and of its end in the order the marks were made.
async fn applying(bound: NonZero<usize>, steps: Steps, faults: &[(&str, &str)]) -> (Vec<String>, Vec<(Edge, String)>) {
    let marks = RefCell::new(Vec::new());
    let changed = async |change: Change| {
        let Change::Remove { name } = change else { return Err(NEVec::new(format!("{change:?} is no removal"))) };
        marks.borrow_mut().push((Edge::Began, name.clone()));
        tokio::task::yield_now().await;
        let failures = faults.iter().filter(|(failing, _)| *failing == name).map(|(_, failure)| (*failure).to_owned()).collect();
        marks.borrow_mut().push((Edge::Ended, name));
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    };
    let mut failures = applied(changed, bound, steps).await.err().into_iter().flatten().collect::<Vec<_>>();
    failures.sort();
    (failures, marks.into_inner())
}

#[rstest]
// A bound of one runs the changes of a step in turn, each ending before the next starts.
#[case::one_at_a_time(const { NonZero::new(1).unwrap() }, &["a", "b", "c"], 1)]
#[case::two_of_five(const { NonZero::new(2).unwrap() }, &["a", "b", "c", "d", "e"], 2)]
#[case::bound_reached_exactly(const { NonZero::new(3).unwrap() }, &["a", "b", "c"], 3)]
#[case::bound_past_the_step(const { NonZero::new(4).unwrap() }, &["a", "b"], 2)]
#[case::empty_step(const { NonZero::new(2).unwrap() }, &[], 0)]
#[tokio::test]
async fn changes_of_each_step_run_at_once_up_to_the_bound_and_never_past_it(#[case] bound: NonZero<usize>, #[case] names: &[&str], #[case] peak: usize) {
    let (failures, marks) = applying(bound, Steps { prepared: removals(names), wanted: removals(names), pooled: removals(names), cleared: removals(names) }, &[]).await;
    let open = marks.iter().scan(0_usize, |open, (edge, _)| {
        *open = match edge {
            Edge::Began => *open + 1,
            Edge::Ended => *open - 1,
        };
        Some(*open)
    });
    // STANDARD 02[10]: every concurrent call takes its bound from its caller, and each step runs as many changes at once as its bound lets.
    assert_eq!(open.max().unwrap_or_default(), peak, "most changes running at once, {} changes in each step under a bound of {bound}", names.len());
    let mut ended = marks.iter().filter(|(edge, _)| *edge == Edge::Ended).map(|(_, name)| name.as_str()).collect::<Vec<_>>();
    ended.sort_unstable();
    let mut each = [names; 4].concat();
    each.sort_unstable();
    assert_eq!((failures, ended), (vec![], each), "each change of each step runs to its end, under a bound of {bound}");
}

#[tokio::test]
async fn each_step_starts_once_the_one_before_it_ends() {
    let order @ [prepared, wanted, pooled, cleared] = [["pull", "orphan"].as_slice(), &["search", "cache"], &["pooler"], &["bridge"]];
    let steps = Steps { prepared: removals(prepared), wanted: removals(wanted), pooled: removals(pooled), cleared: removals(cleared) };
    let (failures, marks) = applying(const { NonZero::new(4).unwrap() }, steps, &[]).await;
    assert_eq!(failures, Vec::<String>::new(), "no change of the plan fails");
    let step = marks.iter().map(|(_, name)| order.iter().position(|names| names.contains(&name.as_str()))).collect::<Vec<_>>();
    // DESIGN [399] and [460]: one apply frees names and creates the network, then creates, recreates, and updates, then does the same of each
    // pooler once its server is ready, then removes the network, with room for every change at once.
    assert_eq!(step, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3].map(Some), "the step of each mark");
}

#[rstest]
#[case::first_step_one_at_a_time(
    const { NonZero::new(1).unwrap() },
    Steps { prepared: removals(&["pull", "network", "orphan"]), wanted: removals(&["search"]), pooled: removals(&["pooler"]), cleared: removals(&["bridge"]) },
    &[("pull", "pull"), ("orphan", "orphan")],
    &["orphan", "pull"],
    &["network", "orphan", "pull"]
)]
#[case::first_step_at_once(
    const { NonZero::new(3).unwrap() },
    Steps { prepared: removals(&["pull", "network", "orphan"]), wanted: removals(&["search"]), pooled: removals(&["pooler"]), cleared: removals(&["bridge"]) },
    &[("pull", "pull"), ("orphan", "orphan")],
    &["orphan", "pull"],
    &["network", "orphan", "pull"]
)]
#[case::second_step(
    const { NonZero::new(2).unwrap() },
    Steps { prepared: removals(&["network"]), wanted: removals(&["search", "cache"]), pooled: removals(&["pooler"]), cleared: removals(&["bridge"]) },
    &[("cache", "cache")],
    &["cache"],
    &["cache", "network", "search"]
)]
// An empty step ends nothing, so the step after it runs.
#[case::last_step_after_an_empty_one(
    const { NonZero::new(2).unwrap() },
    Steps { prepared: removals(&["network"]), wanted: vec![], pooled: vec![], cleared: removals(&["old", "bridge"]) },
    &[("old", "old")],
    &["old"],
    &["bridge", "network", "old"]
)]
#[case::change_failing_twice(
    const { NonZero::new(2).unwrap() },
    Steps { prepared: removals(&["probe", "network"]), wanted: removals(&["search"]), pooled: removals(&["pooler"]), cleared: removals(&["bridge"]) },
    &[("probe", "probe"), ("probe", "helper")],
    &["helper", "probe"],
    &["network", "probe"]
)]
#[tokio::test]
async fn failed_step_ends_the_apply_with_each_of_its_failures_and_no_later_step_runs(
    #[case] bound: NonZero<usize>,
    #[case] steps: Steps,
    #[case] faults: &[(&str, &str)],
    #[case] failed: &[&str],
    #[case] ran: &[&str],
) {
    let (failures, marks) = applying(bound, steps, faults).await;
    let mut ended = marks.iter().filter(|(edge, _)| *edge == Edge::Ended).map(|(_, name)| name.as_str()).collect::<Vec<_>>();
    ended.sort_unstable();
    // DESIGN [428]: the executor orders the changes, and a step left undone leaves no later step to run over it.
    assert_eq!(failures, failed, "each failure of the failed step, under a bound of {bound}");
    assert_eq!(ended, ran, "every change of the failed step runs to its end and none after it, under a bound of {bound}");
}
