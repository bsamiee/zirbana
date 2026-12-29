use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use zirbana_provisioning::execution::Execution;
use zirbana_provisioning::graph::{Action, Change, Graph, Invalid};
use zirbana_provisioning::history::History;
use zirbana_provisioning::outputs::Outputs;

use crate::change;

// --- [FIXTURES] ------------------------------------------------------------------------

const MEMBERS: [&str; 5] = ["server", "database", "cache", "api", "web"];

fn planned(work: &BTreeMap<&'static str, u32>) -> Result<Graph<&'static str, u32>, Invalid<&'static str>> {
    let plan = |address: &'static str| change(address, Action::Check, work.get(address).copied().unwrap_or_default());
    let part = |address| Change { part_of: Some("server"), ..plan(address) };
    let needing = |address, needed| Change { dependencies: [(needed, BTreeSet::new())].into(), ..plan(address) };
    Graph::new([plan("server"), part("database"), part("cache"), needing("api", "database"), needing("web", "cache")], [])
}

fn due(history: &mut History<&'static str, u32, fmt::Error>, work: &[(&'static str, u32)]) -> Result<BTreeSet<&'static str>, Invalid<&'static str>> {
    let (graph, refused) = history.resume(planned(&work.iter().copied().collect())?, |_| false);
    Ok(graph.iter().filter(|change| change.action != Action::Keep && !refused.contains_key(change.address)).map(|change| change.address).collect())
}

fn ended(failed: &[&'static str], withheld: &[&'static str]) -> Execution<&'static str, Arc<fmt::Error>> {
    let is_completed = |address: &&str| !failed.contains(address) && !withheld.contains(address);
    Execution {
        completed: MEMBERS.into_iter().filter(is_completed).map(|address| (address, Outputs::default())).collect(),
        failed: failed.iter().map(|address| (*address, Arc::new(fmt::Error))).collect(),
        withheld: withheld.iter().map(|address| (*address, BTreeMap::new())).collect(),
    }
}

fn first(failed: &[&'static str]) -> History<&'static str, u32, fmt::Error> {
    let mut history = History::default();
    history.record(MEMBERS.map(|address| (address, 0)).into(), &ended(failed, &[]), |_| true);
    history
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing(&[], &[])]
#[case::a_part_with_its_whole_and_what_needs_it(&[("database", 1)], &["server", "database", "api"])]
#[case::a_whole_alone(&[("server", 1)], &["server"])]
#[case::a_change_nothing_needs(&[("web", 1)], &["web"])]
fn a_change_repeats_what_follows_it_and_nothing_else(#[case] work: &[(&'static str, u32)], #[case] want: &[&'static str]) -> Result<(), Invalid<&'static str>> {
    assert_eq!(due(&mut first(&[]), work)?, want.iter().copied().collect());
    Ok(())
}

#[test]
fn an_address_declared_again_runs_again() -> Result<(), Invalid<&'static str>> {
    let mut history = first(&[]);
    history.retain(|address| *address != "web");
    assert_eq!(due(&mut history, &[])?, ["web"].into());
    Ok(())
}

#[test]
fn a_refusal_holds_until_something_it_needs_changes() -> Result<(), Invalid<&'static str>> {
    let mut history = first(&["api"]);
    assert_eq!((due(&mut history, &[])?, history.has_completed(&"api")), (BTreeSet::new(), false));
    assert_eq!(due(&mut history, &[("database", 1)])?, ["server", "database", "api"].into());
    Ok(())
}

#[test]
fn an_attempt_cut_short_repeats_what_was_due_alone() -> Result<(), Invalid<&'static str>> {
    let (mut history, edited) = (first(&[]), [("database", 1)]);
    due(&mut history, &edited)?;
    let works = MEMBERS.map(|address| (address, u32::from(address == "database"))).into();
    history.record(works, &ended(&[], &["server", "api", "cache", "web"]), |_| true);
    assert_eq!(due(&mut history, &edited)?, ["server", "api"].into());
    Ok(())
}
