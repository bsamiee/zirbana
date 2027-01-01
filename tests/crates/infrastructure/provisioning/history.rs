use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use rstest::rstest;
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Execution, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, Invalid};
use zirbana_provisioning::history::History;
use zirbana_provisioning::outputs::Outputs;

use crate::{Object, TestResources, change};

// --- [VALUES] --------------------------------------------------------------------------

const MEMBERS: [Object; 5] = [Object::Server, Object::Database, Object::Cache, Object::Api, Object::Web];

// --- [FIXTURES] ------------------------------------------------------------------------

fn planned(work: &BTreeMap<Object, u32>) -> Result<Graph<TestResources<Object, u32>>, Invalid<Object>> {
    let plan = |address: Object| change(address, Action::Check, work.get(&address).copied().unwrap_or_default());
    let part = |address| Change { part_of: Some(Object::Server), ..plan(address) };
    let needing = |address, needed| Change { dependencies: [(needed, BTreeSet::new())].into(), ..plan(address) };
    Graph::new([plan(Object::Server), part(Object::Database), part(Object::Cache), needing(Object::Api, Object::Database), needing(Object::Web, Object::Cache)], [])
}

fn works(edited: &[(Object, u32)]) -> BTreeMap<Object, u32> { MEMBERS.map(|address| (address, 0)).into_iter().chain(edited.iter().copied()).collect() }

fn ended(failed: &[Object], withheld: &[Object]) -> Execution<TestResources<Object, u32>> {
    let failed = failed.iter().map(|address| (*address, Unfinished::Failed(Failure::Effect(ErrorKind::NotFound.into()))));
    let withheld = withheld.iter().map(|address| (*address, Unfinished::Withheld(BTreeMap::new())));
    let unfinished = failed.chain(withheld).collect::<BTreeMap<_, _>>();
    let completed = MEMBERS.into_iter().filter(|address| !unfinished.contains_key(address)).map(|address| (address, Outputs::default())).collect();
    Execution { completed, unfinished }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_part_with_its_whole_and_what_needs_it(&[], None, &[(Object::Database, 1)], &[Object::Server, Object::Database, Object::Api])]
#[case::a_whole_without_its_parts(&[], None, &[(Object::Server, 1)], &[Object::Server])]
#[case::no_refused_change(&[Object::Api], None, &[], &[])]
#[case::a_refused_change_once_something_it_needs_changes(&[Object::Api], None, &[(Object::Database, 1)], &[Object::Server, Object::Database, Object::Api])]
#[case::what_waits_and_was_withheld(&[], Some([&[Object::Api][..], &[Object::Server, Object::Cache, Object::Web]]), &[(Object::Database, 1)], &[Object::Server, Object::Api])]
#[case::a_completed_change_that_waits_again(&[], Some([&[Object::Web][..], &[]]), &[], &[Object::Web])]
fn a_round_repeats_what_changed_and_what_follows_it(
    #[case] refused: &[Object],
    #[case] attempt: Option<[&[Object]; 2]>,
    #[case] edited: &[(Object, u32)],
    #[case] want: &[Object],
) -> Result<(), Invalid<Object>> {
    let mut history = History::default();
    history.resume(planned(&works(&[]))?, |_| false);
    history.record(&ended(refused, &[]), |_| Some(()));
    if let Some([waiting, withheld]) = attempt {
        history.resume(planned(&works(edited))?, |_| false);
        history.record(&ended(waiting, withheld), |_| None);
    }
    let (graph, refusals) = history.resume(planned(&works(edited))?, |_| false);
    let due = graph.iter().filter(|change| change.action != Action::Keep && !refusals.contains_key(&change.address)).map(|change| change.address).collect::<BTreeSet<_>>();
    assert_eq!(due, want.iter().copied().collect());
    let completed = graph.iter().map(|change| change.address).filter(|address| history.completed(address).is_some()).collect::<BTreeSet<_>>();
    assert_eq!(completed, MEMBERS.into_iter().filter(|address| !due.contains(address) && !refusals.contains_key(address)).collect());
    Ok(())
}

#[test]
fn an_address_declared_again_runs_again() -> Result<(), Invalid<Object>> {
    let mut history = History::<_, ()>::default();
    history.resume(planned(&works(&[]))?, |_| false);
    history.record(&ended(&[], &[]), |_| None);
    history.retain(|address| *address != Object::Web);
    let (graph, _) = history.resume(planned(&works(&[]))?, |_| false);
    assert_eq!(graph.iter().filter(|change| change.action != Action::Keep).map(|change| change.address).collect::<Vec<_>>(), [Object::Web]);
    Ok(())
}
