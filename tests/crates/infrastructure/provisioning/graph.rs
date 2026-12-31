use core::{assert_matches, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde::Deserialize;
use uuid::Uuid;
use zirbana_costs::prices::{Charge, Measure, Price, Term, Tier, UnitPrice};
use zirbana_costs::rates::{Cost, Currency, Period, Rate};
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::graph::{Action, Change, Graph, Hold, Invalid, Wait};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request, State};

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

#[rstest]
#[case::duplicate_address(vec![plan(Object::Disk, Action::Create, []), plan(Object::Disk, Action::Update, [])], &[], Invalid::Repeated(Object::Disk))]
#[case::protected_removal(vec![plan(Object::Disk, Action::Remove, [])], &[(Object::Disk, recorded(Request { protected: true, ..made() }))], Invalid::Protected(Object::Disk))]
#[case::protected_replacement(vec![plan(Object::Disk, Action::Replace, [])], &[(Object::Disk, recorded(Request { protected: true, ..made() }))], Invalid::Protected(Object::Disk))]
#[case::missing_dependency(vec![plan(Object::Server, Action::Create, [Object::Disk])], &[], Invalid::Missing { change: Object::Server, needs: Object::Disk })]
#[case::missing_producer(vec![Change { inputs: [Object::Disk].into(), ..plan(Object::Server, Action::Create, []) }], &[],
    Invalid::Missing { change: Object::Server, needs: Object::Disk })]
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

#[test]
fn removal_waits_for_all_recorded_consumers_to_release_the_dependency() -> Result<(), Invalid<Object>> {
    let records = BTreeMap::from([(Object::Network, recorded(made())), (Object::Server, needing(Object::Network)), (Object::Volume, needing(Object::Network))]);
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
fn a_reviewed_graph_accepts_only_progress_from_its_release() -> Result<(), Invalid<Object>> {
    let release = Uuid::new_v4();
    let planned = |action, basis| Graph::new([Change { basis, ..plan(Object::Disk, action, []) }], []);
    let ordered = |action, basis| Request { release: Some(release), basis, ..Request::new(action, 0_u32) };
    let created = recorded(ordered(Action::Create, None));
    let failed = Request { state: State::Rejected { at: Timestamp::UNIX_EPOCH, reason: "no capacity".to_owned() }, ..ordered(Action::Replace, created.basis()) };
    let abandoned = Record { abandoned: vec![failed], ..created.clone() };
    let changed = Record { latest: Some(Request::new(Action::Update, 0_u32)), ..abandoned.clone() };
    let (creating, replacing) = (planned(Action::Create, None)?, planned(Action::Replace, created.basis())?);
    let plans = [(&creating, release, &created), (&creating, Uuid::nil(), &created), (&replacing, release, &abandoned), (&creating, release, &abandoned), (&replacing, release, &changed)];
    assert_eq!(plans.map(|(graph, release, record)| graph.carries(release, &Object::Disk, record)), [true, false, true, false, false]);
    Ok(())
}

#[test]
fn an_open_request_goes_on_for_its_own_work_alone() -> Result<(), ChangeError<Object>> {
    let mut record = recorded(made());
    let open = record.intend(&Object::Disk, Request::new(Action::Update, 0_u32))?;
    let before = record.clone();
    let refused = record.intend(&Object::Disk, Request::new(Action::Update, 1_u32));
    assert_matches!(refused, Err(ChangeError { address: Object::Disk, request: Some(id), fault: Fault::Open }) if id == open);
    assert_eq!((record.intend(&Object::Disk, Request::new(Action::Update, 0_u32))?, record), (open, before));
    Ok(())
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
fn review_follows_unchanged_dependencies_and_totals_costs_by_currency() -> Result<(), Box<dyn core::error::Error>> {
    let monthly = |amount, currency| Charge::Usage { cost: Rate { amount, currency, per: Period::Month }.into() };
    let price = |charge| Price { product: "of its list".to_owned(), charge };
    let tiers = vec![Tier { from: Decimal::ZERO, amount: Decimal::new(36, 2), .. }];
    let stored = price(Charge::Metered { price: UnitPrice { currency: Currency::USD, measure: Some(Measure::Gigabyte), per: Some(Period::Month), tiers } });
    let storage = price(monthly(Decimal::new(45, 1), Currency::USD));
    let disk = Change { cost: Some(vec![storage, stored.clone()]), ..plan(Object::Disk, Action::Create, []) };
    let image = plan(Object::Image, Action::Keep, [Object::Disk]);
    let graph = |cost| Graph::new([Change { cost, ..plan(Object::Server, Action::Replace, [Object::Image]) }, image.clone(), disk.clone()], []);

    let hourly = Cost::from(Rate { amount: Decimal::new(14_286, 5), currency: Currency::USD, per: Period::Hour }).capped(96.into());
    let euro = "EUR".parse::<Currency>()?;
    let priced = graph(Some(vec![price(Charge::Usage { cost: hourly }), stored.clone(), price(monthly(3.into(), euro))]))?;
    assert_eq!(priced.waits().get(&Object::Server), Some(&BTreeMap::from([(&Object::Disk, Wait::Success)])));
    let totals = priced.cost().into_iter().flatten().map(|cost| (cost.currency, cost.monthly)).collect::<Vec<_>>();
    assert_eq!(totals, [(euro, 3.into()), (Currency::USD, Decimal::new(1_005, 1))], "a server costs no more than its cap in a whole month");
    assert_eq!(priced.metered().collect::<Vec<_>>(), [&stored], "a rate by use is named once and never added up");
    assert_eq!(Graph::deserialize(serde_json::to_value(&priced)?)?, priced);

    let term = |amount: u32, count| Term { id: String::new(), currency: Currency::USD, amount: amount.into(), count, period: Period::Month, .. };
    let terms = Charge::Prepaid { terms: vec![term(10, NonZero::<u32>::MIN), term(90, const { NonZero::new(12).unwrap() })] };
    assert_eq!([graph(None)?.cost(), graph(Some(vec![price(terms)]))?.cost()], [None, None], "one unknown price leaves the total unknown");
    Ok(())
}
