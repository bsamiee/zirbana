use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use zirbana_provisioning::execution::{Execution, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, Invalid};
use zirbana_provisioning::history::History;
use zirbana_provisioning::outputs::Outputs;

use crate::{Object, TestResources, change};

// --- [FIXTURES] ------------------------------------------------------------------------

const MEMBERS: [Object; 5] = [Object::Server, Object::Database, Object::Cache, Object::Api, Object::Web];

fn planned(work: &BTreeMap<Object, u32>) -> Result<Graph<TestResources<Object, u32>>, Invalid<Object>> {
    let plan = |address: Object| change(address, Action::Check, work.get(&address).copied().unwrap_or_default());
    let part = |address| Change { part_of: Some(Object::Server), ..plan(address) };
    let needing = |address, needed| Change { dependencies: [(needed, BTreeSet::new())].into(), ..plan(address) };
    Graph::new([plan(Object::Server), part(Object::Database), part(Object::Cache), needing(Object::Api, Object::Database), needing(Object::Web, Object::Cache)], [])
}

fn due(history: &mut History<TestResources<Object, u32>, fmt::Error>, work: &[(Object, u32)]) -> Result<BTreeSet<Object>, Invalid<Object>> {
    let (graph, refused) = history.resume(planned(&work.iter().copied().collect())?, |_| false);
    Ok(graph.iter().filter(|change| change.action != Action::Keep && !refused.contains_key(&change.address)).map(|change| change.address).collect())
}

fn ended(failed: &[Object], pending: &[Object], withheld: &[Object]) -> Execution<TestResources<Object, u32>, Arc<fmt::Error>> {
    let failed = failed.iter().map(|address| (*address, Unfinished::Failed(Arc::new(fmt::Error))));
    let pending = pending.iter().map(|address| (*address, Unfinished::Pending(Arc::new(fmt::Error))));
    let withheld = withheld.iter().map(|address| (*address, Unfinished::Withheld(BTreeMap::new())));
    let unfinished = failed.chain(pending).chain(withheld).collect::<BTreeMap<_, _>>();
    let completed = MEMBERS.into_iter().filter(|address| !unfinished.contains_key(address)).map(|address| (address, Outputs::default())).collect();
    Execution { completed, unfinished }
}

fn first(failed: &[Object]) -> History<TestResources<Object, u32>, fmt::Error> {
    let mut history = History::default();
    history.record(MEMBERS.map(|address| (address, 0)).into(), &ended(failed, &[], &[]), |_| true);
    history
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing(&[], &[])]
#[case::a_part_with_its_whole_and_what_needs_it(&[(Object::Database, 1)], &[Object::Server, Object::Database, Object::Api])]
#[case::a_whole_alone(&[(Object::Server, 1)], &[Object::Server])]
#[case::a_change_nothing_needs(&[(Object::Web, 1)], &[Object::Web])]
fn a_change_repeats_what_follows_it_and_nothing_else(#[case] work: &[(Object, u32)], #[case] want: &[Object]) -> Result<(), Invalid<Object>> {
    assert_eq!(due(&mut first(&[]), work)?, want.iter().copied().collect());
    Ok(())
}

#[test]
fn an_address_declared_again_runs_again() -> Result<(), Invalid<Object>> {
    let mut history = first(&[]);
    history.retain(|address| *address != Object::Web);
    assert_eq!(due(&mut history, &[])?, [Object::Web].into());
    Ok(())
}

#[test]
fn a_refusal_holds_until_something_it_needs_changes() -> Result<(), Invalid<Object>> {
    let mut history = first(&[Object::Api]);
    assert_eq!((due(&mut history, &[])?, history.has_completed(&Object::Api)), (BTreeSet::new(), false));
    assert_eq!(due(&mut history, &[(Object::Database, 1)])?, [Object::Server, Object::Database, Object::Api].into());
    Ok(())
}

#[rstest]
#[case::withheld(&[], &[Object::Server, Object::Api, Object::Cache, Object::Web])]
#[case::waiting(&[Object::Api], &[Object::Server, Object::Cache, Object::Web])]
fn an_attempt_cut_short_repeats_what_was_due_alone(#[case] pending: &[Object], #[case] withheld: &[Object]) -> Result<(), Invalid<Object>> {
    let (mut history, edited) = (first(&[]), [(Object::Database, 1)]);
    due(&mut history, &edited)?;
    let works = MEMBERS.map(|address| (address, u32::from(address == Object::Database))).into();
    history.record(works, &ended(&[], pending, withheld), |_| true);
    assert_eq!(due(&mut history, &edited)?, [Object::Server, Object::Api].into());
    Ok(())
}

#[test]
fn a_change_that_waits_again_no_longer_counts_as_completed() -> Result<(), Invalid<Object>> {
    let mut history = first(&[]);
    history.record([(Object::Web, 0)].into(), &ended(&[], &[Object::Web], &[]), |_| true);
    assert_eq!((due(&mut history, &[])?, history.has_completed(&Object::Web)), ([Object::Web].into(), false));
    Ok(())
}
