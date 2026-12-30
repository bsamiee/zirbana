use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde::Deserialize;
use uuid::Uuid;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::graph::{Action, Change, Charge, Graph, Hold, Invalid, Wait};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};

use crate::{Object, TestResources, Work, change, changes};

// --- [FIXTURES] ------------------------------------------------------------------------

fn recorded<const N: usize>(dependencies: [Object; N], protected: bool) -> Record<TestResources<Object, u32>> {
    let request = Request {
        id: Uuid::new_v4(),
        at: Timestamp::now(),
        action: Action::Create,
        work: 0,
        dependencies: dependencies.into(),
        protected,
        basis: None,
        outcome: Some(Outcome { at: Timestamp::now(), result: Ok(Outputs::default()) }),
        ..
    };
    Record { current: Some(request), .. }
}

fn naming(object: Object) -> Record<TestResources<Object, u32>> { recorded([], false).map(|request| Request { references: [object].into(), ..request }) }

fn plan<const N: usize>(address: Object, action: Action, dependencies: [Object; N]) -> Change<TestResources<Object, u32>> {
    Change { dependencies: dependencies.map(|needed| (needed, BTreeSet::new())).into(), ..change(address, action, 0) }
}

fn referring<const N: usize>(address: Object, action: Action, references: [Object; N]) -> Change<TestResources<Object, u32>> { Change { references: references.into(), ..change(address, action, 0) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::duplicate_address(vec![plan(Object::Disk, Action::Create, []), plan(Object::Disk, Action::Update, [])], &[], Invalid::Repeated(Object::Disk))]
#[case::protected_removal(vec![plan(Object::Disk, Action::Remove, [])], &[(Object::Disk, recorded([], true))], Invalid::Protected(Object::Disk))]
#[case::protected_replacement(vec![plan(Object::Disk, Action::Replace, [])], &[(Object::Disk, recorded([], true))], Invalid::Protected(Object::Disk))]
#[case::missing_dependency(vec![plan(Object::Server, Action::Create, [Object::Disk])], &[], Invalid::Missing { change: Object::Server, needs: Object::Disk })]
#[case::missing_producer(vec![Change { inputs: [Object::Disk].into(), ..plan(Object::Server, Action::Create, []) }], &[],
    Invalid::Missing { change: Object::Server, needs: Object::Disk })]
#[case::unchanged_consumer(vec![plan(Object::Disk, Action::Remove, [])], &[(Object::Disk, recorded([], false)), (Object::Server, recorded([Object::Disk], false))],
    Invalid::Stranded { removed: Object::Disk, consumer: Object::Server, hold: Hold::Dependency })]
#[case::retained_dependency(vec![plan(Object::Disk, Action::Remove, []), plan(Object::Server, Action::Update, [Object::Disk])],
    &[(Object::Server, recorded([Object::Disk], false))], Invalid::Stranded { removed: Object::Disk, consumer: Object::Server, hold: Hold::Dependency })]
#[case::unchanged_reference(vec![plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Check, [])], &[(Object::Web, naming(Object::Api))],
    Invalid::Stranded { removed: Object::Api, consumer: Object::Web, hold: Hold::Reference })]
#[case::new_reference(vec![plan(Object::Api, Action::Remove, []), referring(Object::Web, Action::Create, [Object::Api])], &[],
    Invalid::Stranded { removed: Object::Api, consumer: Object::Web, hold: Hold::Reference })]
#[case::cycles(vec![plan(Object::Disk, Action::Run, [Object::Server]), plan(Object::Server, Action::Run, [Object::Disk]), plan(Object::Zone, Action::Run, [Object::Zone])], &[],
    Invalid::Cycles(vec![[Object::Disk, Object::Server].into(), [Object::Zone].into()]))]
fn invalid_plans_report_the_conflicting_addresses(
    #[case] changes: Vec<Change<TestResources<Object, u32>>>,
    #[case] records: &[(Object, Record<TestResources<Object, u32>>)],
    #[case] refusal: Invalid<Object>,
) {
    assert_eq!(Graph::new(changes, records.iter().map(|(address, record)| (address, record))), Err(refusal));
}

#[test]
fn removal_waits_for_all_recorded_consumers_to_release_the_dependency() -> Result<(), Invalid<Object>> {
    let records = BTreeMap::from([(Object::Network, recorded([], false)), (Object::Server, recorded([Object::Network], false)), (Object::Volume, recorded([Object::Network], false))]);
    let changes = [plan(Object::Network, Action::Remove, []), plan(Object::Server, Action::Remove, []), plan(Object::Volume, Action::Update, [])];
    let graph = Graph::new(changes, &records)?;
    let consumers = BTreeMap::from([(&Object::Server, Wait::Release), (&Object::Volume, Wait::Release)]);
    assert_eq!(graph.waits(), BTreeMap::from([(&Object::Network, consumers), (&Object::Server, BTreeMap::new()), (&Object::Volume, BTreeMap::new())]));
    assert_eq!(graph.last().map(|last| last.address), Some(Object::Network));
    Ok(())
}

#[rstest]
#[case::two_apps_name_each_other([referring(Object::Api, Action::Create, [Object::Web]), referring(Object::Web, Action::Create, [Object::Api])], &[], &[])]
#[case::the_holder_is_removed_too([plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Remove, [])], &[(Object::Web, naming(Object::Api))],
    &[(Object::Api, Object::Web, Wait::Release)])]
#[case::removed_objects_name_each_other([plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Remove, [])],
    &[(Object::Api, naming(Object::Web)), (Object::Web, naming(Object::Api))], &[])]
#[case::one_lets_go_of_the_other([plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Update, [])],
    &[(Object::Api, naming(Object::Web)), (Object::Web, naming(Object::Api))], &[(Object::Api, Object::Web, Wait::Release)])]
fn a_reference_orders_only_a_removal_behind_a_holder_that_lets_go(
    #[case] changes: [Change<TestResources<Object, u32>>; 2],
    #[case] records: &[(Object, Record<TestResources<Object, u32>>)],
    #[case] expected: &[(Object, Object, Wait)],
) -> Result<(), Invalid<Object>> {
    let graph = Graph::new(changes, records.iter().map(|(address, record)| (address, record)))?;
    let waits = graph.waits().into_iter().flat_map(|(address, waits)| waits.into_iter().map(move |(on, wait)| (*address, *on, wait))).collect::<Vec<_>>();
    assert_eq!(waits, expected);
    Ok(())
}

#[test]
fn a_reviewed_graph_accepts_only_progress_from_its_release() -> Result<(), Box<dyn core::error::Error>> {
    let release = Uuid::new_v4();
    let mut record = Record::default();
    let graph = Graph::new([plan(Object::Disk, Action::Create, [])], [])?;
    record.intend(&Object::Disk, Action::Create, 0, None, Some(release))?;
    record.complete(Outputs::default());
    assert!(graph.carries(release, &Object::Disk, &record));
    assert!(!graph.carries(Uuid::nil(), &Object::Disk, &record));
    let replacement = Change { basis: record.basis(), ..plan(Object::Disk, Action::Replace, []) };
    let replacing = Graph::new([replacement], [])?;
    let failed = Request {
        id: Uuid::new_v4(),
        release: Some(release),
        at: Timestamp::UNIX_EPOCH,
        action: Action::Replace,
        work: 0,
        basis: record.basis(),
        outcome: Some(Outcome { at: Timestamp::UNIX_EPOCH, result: Err("no capacity".to_owned()) }),
        ..
    };
    record.abandoned.push(failed);
    assert!(replacing.carries(release, &Object::Disk, &record));
    assert!(!graph.carries(release, &Object::Disk, &record));
    let later = record.intend(&Object::Disk, Action::Update, 0, None, None)?;
    let snapshot = record.clone();
    let conflicting = record.intend(&Object::Disk, Action::Update, 1, None, Some(release));
    assert_matches!(conflicting, Err(ChangeError { address: Object::Disk, request: Some(id), fault: Fault::Open }) if id == later);
    assert_eq!(record, snapshot);
    assert_eq!(record.intend(&Object::Disk, Action::Update, 0, None, None)?, later, "the same work continues its request");
    assert!(!replacing.carries(release, &Object::Disk, &record));
    Ok(())
}

#[property_test]
fn a_saved_plan_reads_back_as_it_was_reviewed(#[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>) {
    let graph = Graph::new(plan, [])?;
    prop_assert_eq!(Graph::<_>::deserialize(serde_json::to_value(&graph)?)?, graph);
}

#[property_test]
fn selection_includes_transitive_dependencies_and_reports_affected_consumers(#[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>, chosen: [bool; 10]) {
    let dependencies = |address: usize| {
        let expand = |known: &BTreeSet<usize>| {
            let direct = known.iter().filter_map(|index| plan.get(*index)).flat_map(|change| change.dependencies.keys()).copied().collect();
            (!known.is_superset(&direct)).then(|| known | &direct)
        };
        iter::successors(Some(BTreeSet::from([address])), expand).last().unwrap_or_default()
    };
    let selected = |address: usize| chosen.get(address) == Some(&true);
    let included = (0..plan.len()).filter(|address| selected(*address)).flat_map(dependencies).collect::<BTreeSet<_>>();
    let affected = (0..plan.len()).filter(|address| !included.contains(address) && !dependencies(*address).is_disjoint(&included)).collect::<BTreeSet<_>>();
    let (graph, reported) = Graph::new(plan.into_iter().rev(), [])?.select(|change| selected(change.address));
    prop_assert_eq!((graph.iter().map(|change| change.address).collect::<BTreeSet<_>>(), reported), (included, affected));
}

#[test]
fn review_follows_unchanged_dependencies_and_totals_costs_by_currency() -> Result<(), Invalid<Object>> {
    let charge = |amount, currency: &str| Charge { amount, currency: currency.to_owned(), per: Some("month".to_owned()), .. };
    let stored = Charge { per: Some("GiB per month".to_owned()), by_use: true, ..charge(Decimal::new(36, 2), "USD") };
    let disk = Change { cost: Some(vec![charge(Decimal::new(45, 1), "USD"), stored.clone()]), ..plan(Object::Disk, Action::Create, []) };
    let image = plan(Object::Image, Action::Keep, [Object::Disk]);
    let server = |cost| Change { cost, ..plan(Object::Server, Action::Replace, [Object::Image]) };
    let priced = Graph::new([server(Some(vec![charge(Decimal::from(12), "USD"), stored.clone(), charge(Decimal::from(3), "EUR")])), image.clone(), disk.clone()], [])?;
    assert_eq!(priced.waits().get(&Object::Server), Some(&BTreeMap::from([(&Object::Disk, Wait::Success)])));
    assert_eq!(priced.cost(), Some(vec![charge(Decimal::from(3), "EUR"), charge(Decimal::new(165, 1), "USD"), stored]), "a rate by use is named once and never added up");
    let excessive = server(Some(vec![charge(Decimal::MAX, "USD")]));
    assert_eq!(Graph::new([excessive, image.clone(), disk.clone()], [])?.cost(), None, "a total outside decimal range is unknown");
    assert_eq!(Graph::new([server(None), image, disk], [])?.cost(), None, "one unknown price leaves the total unknown");
    Ok(())
}
