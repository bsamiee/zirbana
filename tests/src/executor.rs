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
//! Every change of a plan of `local` is carried out by the executor through `Drivers` of the test's own, which mark each change they carry out
//! and fail the one a case names, from decisions [225], [428], [440], and [488] and `ARCHITECTURE.md` section 02.1:
//! - `guested(drivers, agent, guest)`: the agent of `start: 'login'` booted out before the guest's step
//! - `carried(drivers, bound, install, containers, daemons)`: the engine's own copy where it differs, the timer that runs it, the containers'
//!   steps, and each daemon in its plan's order, the first failure ending the apply
//!
//! What a real daemon settles, a pull, a create, or a removal carried out, is a live case of `live-tests/tests/apply_brings_docker_to_local.rs`.

use core::cell::{Cell, RefCell};
use core::num::NonZero;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::Scope;
use zirbana_executor::{Drivers, applied, carried, guested};
use zirbana_planner::docker::{Change, Steps};
use zirbana_planner::guest::Guest;
use zirbana_planner::plan::Install;
use zirbana_planner::supervisor::{self, Act};

/// What an apply did: the failures it returned and the name of each change that ran to its end, each sorted, the most changes that ran at once,
/// and the name of each change at its start and at its end, in the order each was marked.
struct Applied {
    failures: Vec<String>,
    ended: Vec<String>,
    peak: usize,
    marks: Vec<String>,
}

/// A removal of each name, in its order.
fn removals(names: &[&str]) -> Vec<Change> { names.iter().map(|name| Change::Remove { name: (*name).to_owned() }).collect() }

/// Carries out `steps` under `bound`, each removal failing with each failure `faults` pairs with its name.
async fn applying(bound: NonZero<usize>, steps: Steps, faults: &[(&str, &str)]) -> Applied {
    let (open, peak, marks, ended) = (Cell::new(0_usize), Cell::new(0_usize), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let changed = async |change: Change| {
        let Change::Remove { name } = change else { return Err(NEVec::new(format!("{change:?} is no removal"))) };
        open.set(open.get() + 1);
        peak.set(peak.get().max(open.get()));
        marks.borrow_mut().push(name.clone());
        tokio::task::yield_now().await;
        open.set(open.get() - 1);
        marks.borrow_mut().push(name.clone());
        let failures = faults.iter().filter(|(failing, _)| *failing == name).map(|(_, failure)| (*failure).to_owned()).collect();
        ended.borrow_mut().push(name);
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    };
    let mut failures = applied(changed, bound, steps).await.err().into_iter().flatten().collect::<Vec<_>>();
    let mut ended = ended.into_inner();
    failures.sort_unstable();
    ended.sort_unstable();
    Applied { failures, ended, peak: peak.get(), marks: marks.into_inner() }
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
    let steps = Steps { prepared: removals(names), wanted: removals(names), pooled: removals(names), cleared: removals(names) };
    let Applied { failures, ended, peak: most, marks: _ } = applying(bound, steps, &[]).await;
    let mut each = [names; 4].concat().into_iter().map(str::to_owned).collect::<Vec<_>>();
    each.sort_unstable();
    // STANDARD 02[10]: every concurrent call takes its bound from its caller, and each step runs as many changes at once as its bound lets, each
    // to its end.
    assert_eq!((most, failures, ended), (peak, Vec::<String>::new(), each), "the most changes at once, failures, and changes ended, {} changes in each step under a bound of {bound}", names.len());
}

#[tokio::test]
async fn each_step_starts_once_the_one_before_it_ends() {
    let order @ [prepared, wanted, pooled, cleared] = [["pull", "orphan"].as_slice(), &["search", "cache"], &["pooler"], &["bridge"]];
    let steps = Steps { prepared: removals(prepared), wanted: removals(wanted), pooled: removals(pooled), cleared: removals(cleared) };
    let Applied { failures, ended: _, peak: _, marks } = applying(const { NonZero::new(4).unwrap() }, steps, &[]).await;
    let step = marks.iter().map(|name| order.iter().position(|names| names.contains(&name.as_str()))).collect::<Vec<_>>();
    // DESIGN [399] and [460]: one apply frees names and creates the network, then creates, recreates, and updates, then does the same of each
    // pooler once its server is ready, then removes the network, with room for every change at once.
    assert_eq!((failures, step), (Vec::<String>::new(), [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3].map(Some).to_vec()), "no failure, and the step of each mark");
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
    let Applied { failures, ended, peak: _, marks: _ } = applying(bound, steps, faults).await;
    // DESIGN [428]: the executor orders the changes, and a step left undone leaves no later step to run over it, every change of the failed step
    // run to its end.
    assert_eq!(
        (failures, ended),
        (failed.iter().map(|name| (*name).to_owned()).collect(), ran.iter().map(|name| (*name).to_owned()).collect()),
        "each failure of the failed step and each change ended, under a bound of {bound}"
    );
}

// --- [ORDER]

/// Drivers that mark each change they carry out, by its name, and fail the one of the name `failing`.
struct Marked {
    marks: RefCell<Vec<String>>,
    failing: &'static str,
}

/// The names a failed apply ended with.
#[derive(Debug, PartialEq, Eq)]
struct Failed(Vec<String>);

/// The failures of one step of the containers, as the names they failed with.
impl From<NEVec<Self>> for Failed {
    fn from(value: NEVec<Self>) -> Self { Self(value.into_iter().flat_map(|Self(names)| names).collect()) }
}

impl Marked {
    /// Marks `name` once the runtime ran every other ready task, as a driver's call yields.
    async fn marked(&self, name: &str) -> Result<(), Failed> {
        tokio::task::yield_now().await;
        self.marks.borrow_mut().push(name.to_owned());
        if name == self.failing { Err(Failed(vec![name.to_owned()])) } else { Ok(()) }
    }
}

impl Drivers for Marked {
    type Error = Failed;
    type Fault = Failed;

    async fn guest(&self, _: &Guest) -> Result<(), Failed> { self.marked("guest").await }

    async fn copied(&self, version: &str) -> Result<(), Failed> { self.marked(&format!("copy {version}")).await }

    async fn supervised(&self, change: &supervisor::Change) -> Result<(), Failed> { self.marked(&change.name).await }

    async fn contained(&self, change: Change) -> Result<(), NEVec<Failed>> {
        let Change::Remove { name } = change else { return Err(NEVec::new(Failed(vec![format!("{change:?} is no removal")]))) };
        self.marked(&name).await.map_err(NEVec::new)
    }
}

/// A change of the supervisor's of user scope that removes nothing, by its name.
fn job(name: &str) -> supervisor::Change { supervisor::Change { name: name.to_owned(), scope: Scope::User, act: Act::Remove(BTreeSet::new()), upload: None, ready: None } }

#[rstest]
// DESIGN [440]: the agent of `start: 'login'` would start the guest again under its step, so it goes first.
#[case::agent_of_a_login_start(Some(job("zirbana.lima")), &["zirbana.lima", "guest"])]
#[case::no_agent(None, &["guest"])]
#[tokio::test]
async fn guest_takes_its_step_after_its_agent_is_booted_out(#[case] agent: Option<supervisor::Change>, #[case] want: &[&str]) {
    let drivers = Marked { marks: RefCell::new(Vec::new()), failing: "" };
    let outcome = guested(&drivers, agent.as_ref(), &Guest::Make).await;
    assert_eq!((outcome, drivers.marks.into_inner()), (Ok(()), want.iter().map(|name| (*name).to_owned()).collect()), "agent {agent:?}");
}

#[rstest]
// DESIGN [488]: the copy before the timer that runs it, then the containers, then the daemons in their plan's order.
#[case::copy_differing(true, "", &["copy 1.4.2", "zirbana.tend.43e915c1557a", "pull", "search", "zirbana.tools.local.db", "zirbana.tools.local.api"], None)]
#[case::copy_held(false, "", &["zirbana.tend.43e915c1557a", "pull", "search", "zirbana.tools.local.db", "zirbana.tools.local.api"], None)]
// The first failure ends the apply: a timer, a step of the containers, and a daemon whose probe never passed.
#[case::timer_failing(true, "zirbana.tend.43e915c1557a", &["copy 1.4.2", "zirbana.tend.43e915c1557a"], Some("zirbana.tend.43e915c1557a"))]
#[case::container_failing(false, "pull", &["zirbana.tend.43e915c1557a", "pull"], Some("pull"))]
#[case::daemon_failing(false, "zirbana.tools.local.db", &["zirbana.tend.43e915c1557a", "pull", "search", "zirbana.tools.local.db"], Some("zirbana.tools.local.db"))]
#[tokio::test]
async fn plan_of_local_carries_out_its_copy_its_timer_its_containers_and_its_daemons_in_turn(
    #[case] differs: bool,
    #[case] failing: &'static str,
    #[case] want: &[&str],
    #[case] failed: Option<&str>,
) {
    let drivers = Marked { marks: RefCell::new(Vec::new()), failing };
    let install = Install { version: "1.4.2".to_owned(), differs, timer: job("zirbana.tend.43e915c1557a") };
    let steps = Steps { prepared: removals(&["pull"]), wanted: removals(&["search"]), pooled: vec![], cleared: vec![] };
    let outcome = carried(&drivers, const { NonZero::new(2).unwrap() }, install, steps, &[job("zirbana.tools.local.db"), job("zirbana.tools.local.api")]).await;
    let want = (failed.map_or(Ok(()), |name| Err(Failed(vec![name.to_owned()]))), want.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>());
    assert_eq!((outcome, drivers.marks.into_inner()), want, "copy differing: {differs}, failing: {failing:?}");
}
