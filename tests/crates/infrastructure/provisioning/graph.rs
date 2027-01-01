use core::{error::Error, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use serde::Deserialize;
use zirbana_costs::prices::{Charge, Measure, Price, Term, Tier, UnitPrice};
use zirbana_costs::rates::{Currency, Period, Rate};
use zirbana_provisioning::graph::{Action, Change, Graph, Hold, Invalid, Wait};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use crate::{Object, TestResources, Work, change, changes};

// --- [FIXTURES] ------------------------------------------------------------------------

fn made() -> Request<TestResources<Object, u32>> { Request::new(Action::Create, 0_u32) }

fn recorded(request: Request<TestResources<Object, u32>>) -> Record<TestResources<Object, u32>> {
    let mut record = Record { latest: Some(request), .. };
    record.complete(Outputs::default());
    record
}

fn naming(object: Object) -> Record<TestResources<Object, u32>> { recorded(Request { references: [object].into(), ..made() }) }
fn needing(object: Object) -> Record<TestResources<Object, u32>> { recorded(Request { dependencies: [object].into(), ..made() }) }

fn plan<const N: usize>(address: Object, action: Action, dependencies: [Object; N]) -> Change<TestResources<Object, u32>> {
    Change { dependencies: dependencies.map(|needed| (needed, BTreeSet::new())).into(), ..change(address, action, 0) }
}

fn referring<const N: usize>(address: Object, action: Action, references: [Object; N]) -> Change<TestResources<Object, u32>> { Change { references: references.into(), ..change(address, action, 0) } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EDGES]

#[rstest]
#[case::duplicate_address(vec![plan(Object::Disk, Action::Create, []), plan(Object::Disk, Action::Update, [])], &[], Invalid::Repeated(Object::Disk))]
#[case::missing_dependency(vec![plan(Object::Server, Action::Create, [Object::Disk])], &[], Invalid::Missing { change: Object::Server, needs: Object::Disk })]
#[case::missing_producer(vec![Change { inputs: [Object::Disk].into(), ..plan(Object::Server, Action::Create, []) }], &[],
    Invalid::Missing { change: Object::Server, needs: Object::Disk })]
#[case::protected_removal(vec![plan(Object::Disk, Action::Remove, [])], &[(Object::Disk, recorded(Request { protected: true, ..made() }))], Invalid::Protected(Object::Disk))]
#[case::protected_replacement(vec![plan(Object::Disk, Action::Replace, [])], &[(Object::Disk, recorded(Request { protected: true, ..made() }))], Invalid::Protected(Object::Disk))]
#[case::unchanged_consumer(vec![plan(Object::Disk, Action::Remove, [])], &[(Object::Disk, recorded(made())), (Object::Server, needing(Object::Disk))],
    Invalid::Stranded { removed: Object::Disk, consumer: Object::Server, hold: Hold::Dependency })]
#[case::retained_dependency(vec![plan(Object::Disk, Action::Remove, []), plan(Object::Server, Action::Update, [Object::Disk])],
    &[(Object::Server, needing(Object::Disk))], Invalid::Stranded { removed: Object::Disk, consumer: Object::Server, hold: Hold::Dependency })]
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

#[rstest]
#[case::consumers_that_leave_or_need_it_no_more(vec![plan(Object::Network, Action::Remove, []), plan(Object::Server, Action::Remove, []), plan(Object::Volume, Action::Update, [])],
    &[(Object::Server, needing(Object::Network)), (Object::Volume, needing(Object::Network))], &[(Object::Network, Object::Server, Wait::Release), (Object::Network, Object::Volume, Wait::Release)])]
#[case::two_apps_name_each_other(vec![referring(Object::Api, Action::Create, [Object::Web]), referring(Object::Web, Action::Create, [Object::Api])], &[], &[])]
#[case::the_holder_is_removed_too(vec![plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Remove, [])], &[(Object::Web, naming(Object::Api))],
    &[(Object::Api, Object::Web, Wait::Release)])]
#[case::removed_objects_name_each_other(vec![plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Remove, [])],
    &[(Object::Api, naming(Object::Web)), (Object::Web, naming(Object::Api))], &[])]
#[case::one_lets_go_of_the_other(vec![plan(Object::Api, Action::Remove, []), plan(Object::Web, Action::Update, [])],
    &[(Object::Api, naming(Object::Web)), (Object::Web, naming(Object::Api))], &[(Object::Api, Object::Web, Wait::Release)])]
fn a_removal_waits_for_each_holder_that_lets_go(
    #[case] changes: Vec<Change<TestResources<Object, u32>>>,
    #[case] records: &[(Object, Record<TestResources<Object, u32>>)],
    #[case] expected: &[(Object, Object, Wait)],
) -> Result<(), Invalid<Object>> {
    let graph = Graph::new(changes, records.iter().map(|(address, record)| (address, record)))?;
    let waits = graph.waits().into_iter().flat_map(|(address, waits)| waits.into_iter().map(move |(on, wait)| (*address, *on, wait))).collect::<Vec<_>>();
    assert_eq!(waits, expected);
    Ok(())
}

#[property_test]
fn a_selection_includes_all_that_it_needs(#[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>, chosen: [bool; 10]) {
    let selected = |address: &usize| chosen.get(*address) == Some(&true);
    let expand = |known: &BTreeSet<usize>| {
        let direct = known.iter().filter_map(|index| plan.get(*index)).flat_map(|change| change.dependencies.keys()).copied().collect();
        (!known.is_superset(&direct)).then(|| known | &direct)
    };
    let included = iter::successors(Some((0..plan.len()).filter(selected).collect()), expand).last();
    let graph = Graph::new(plan.iter().rev().cloned(), [])?.select(|change| selected(&change.address));
    prop_assert_eq!(Some(graph.iter().map(|change| change.address).collect::<BTreeSet<_>>()), included);
}

// --- [REVIEWED_PLANS]

#[test]
fn a_saved_plan_waits_through_what_stays_and_totals_what_its_changes_cost() -> Result<(), Box<dyn Error>> {
    let price = |charge| Price { product: "of its list".to_owned(), charge };
    let monthly = |amount: u32| price(Charge::Usage { cost: Rate { amount: amount.into(), currency: Currency::USD, per: Period::Month }.into() });
    let tiers = vec![Tier { from: 0.into(), amount: 1.into(), .. }];
    let traffic = price(Charge::Metered { price: UnitPrice { currency: Currency::USD, measure: Some(Measure::Gigabyte), per: Some(Period::Month), tiers } });
    let costing = |prices, change| Change { cost: Some(prices), ..change };
    let changes = [
        costing(vec![monthly(4), traffic.clone()], plan(Object::Disk, Action::Create, [])),
        costing(vec![monthly(100)], plan(Object::Volume, Action::Keep, [Object::Disk])),
        costing(vec![monthly(5), traffic.clone()], plan(Object::Server, Action::Replace, [Object::Volume])),
    ];
    let graph = Graph::new(changes, [])?;
    assert_eq!(graph.waits().get(&Object::Server), Some(&BTreeMap::from([(&Object::Disk, Wait::Success)])));
    let totals = graph.cost().into_iter().flatten().map(|cost| (cost.currency, cost.monthly)).collect::<Vec<_>>();
    assert_eq!((totals, graph.metered().collect::<Vec<_>>()), (vec![(Currency::USD, 9.into())], vec![&traffic]), "a rate by use is named once and added to nothing");
    assert_eq!(Graph::deserialize(serde_json::to_value(&graph)?)?, graph);
    let terms = [NonZero::<u32>::MIN, NonZero::<u32>::MAX].map(|count| Term { id: String::new(), currency: Currency::USD, amount: 10.into(), count, period: Period::Month, .. });
    let choosing = costing(vec![monthly(4), price(Charge::Prepaid { terms: terms.into() })], plan(Object::Disk, Action::Create, []));
    assert_eq!(Graph::new([choosing], [])?.cost(), None, "a term that nobody chose yet leaves the total unknown");
    Ok(())
}
