use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::Value;
use uuid::Uuid;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::graph::{Action, Change, Charge, Graph, Hold, Input, Invalid, Wait};
use zirbana_provisioning::outputs::{Output, Outputs};
use zirbana_provisioning::record::{Outcome, Record, Request};

use crate::{Work, change, changes};

// --- [FIXTURES] ------------------------------------------------------------------------

fn recorded<const N: usize>(dependencies: [&'static str; N], protected: bool) -> Record<&'static str> {
    let request = Request {
        id: Uuid::new_v4(),
        at: Timestamp::now(),
        action: Action::Create,
        work: Value::Null,
        inputs: Outputs::default(),
        dependencies: dependencies.into(),
        protected,
        basis: None,
        outcome: Some(Outcome { at: Timestamp::now(), result: Ok(Outputs::default()) }),
        ..
    };
    Record { current: Some(request), .. }
}

fn naming(address: &'static str) -> Record<&'static str> { recorded([], false).map(|request| Request { references: [address].into(), ..request }) }

fn plan<const N: usize>(address: &'static str, action: Action, dependencies: [&'static str; N]) -> Change<&'static str> {
    Change { dependencies: dependencies.map(|needed| (needed, BTreeSet::new())).into(), ..change(address, action, ()) }
}

fn referring<const N: usize>(address: &'static str, action: Action, references: [&'static str; N]) -> Change<&'static str> { Change { references: references.into(), ..change(address, action, ()) } }

fn disk_input(name: &str, output: Output) -> Vec<Change<&'static str>> {
    vec![Change { outputs: [("id".to_owned(), Output::of::<String>())].into(), ..change("disk", Action::Create, ()) }, Change {
        inputs: [("disk".to_owned(), Input { producer: "disk", name: name.to_owned(), output })].into(),
        ..change("server", Action::Create, ())
    }]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::duplicate_address(vec![plan("disk", Action::Create, []), plan("disk", Action::Update, [])], &[], Invalid::Repeated("disk"))]
#[case::protected_removal(vec![plan("disk", Action::Remove, [])], &[("disk", recorded([], true))], Invalid::Protected("disk"))]
#[case::protected_replacement(vec![plan("disk", Action::Replace, [])], &[("disk", recorded([], true))], Invalid::Protected("disk"))]
#[case::missing_dependency(vec![plan("server", Action::Create, ["disk"])], &[], Invalid::Missing { change: "server", needs: "disk" })]
#[case::missing_output(disk_input("name", Output::of::<String>()), &[], Invalid::Undeclared { change: "server", input: "disk".to_owned() })]
#[case::output_type_mismatch(disk_input("id", Output::of::<u32>()), &[], Invalid::Undeclared { change: "server", input: "disk".to_owned() })]
#[case::output_visibility_mismatch(disk_input("id", Output::Secret), &[], Invalid::Undeclared { change: "server", input: "disk".to_owned() })]
#[case::unchanged_consumer(vec![plan("disk", Action::Remove, [])], &[("disk", recorded([], false)), ("server", recorded(["disk"], false))],
    Invalid::Stranded { removed: "disk", consumer: "server", hold: Hold::Dependency })]
#[case::retained_dependency(vec![plan("disk", Action::Remove, []), plan("server", Action::Update, ["disk"])], &[("server", recorded(["disk"], false))],
    Invalid::Stranded { removed: "disk", consumer: "server", hold: Hold::Dependency })]
#[case::unchanged_reference(vec![plan("api", Action::Remove, []), plan("web", Action::Check, [])], &[("web", naming("api"))],
    Invalid::Stranded { removed: "api", consumer: "web", hold: Hold::Reference })]
#[case::new_reference(vec![plan("api", Action::Remove, []), referring("web", Action::Create, ["api"])], &[],
    Invalid::Stranded { removed: "api", consumer: "web", hold: Hold::Reference })]
#[case::cycles(vec![plan("disk", Action::Run, ["server"]), plan("server", Action::Run, ["disk"]), plan("zone", Action::Run, ["zone"])], &[],
    Invalid::Cycles(vec![["disk", "server"].into(), ["zone"].into()]))]
fn invalid_plans_report_the_conflicting_addresses(#[case] changes: Vec<Change<&str>>, #[case] records: &[(&str, Record<&str>)], #[case] refusal: Invalid<&str>) {
    assert_eq!(Graph::new(changes, records.iter().map(|(address, record)| (address, record))), Err(refusal));
}

#[test]
fn removal_waits_for_all_recorded_consumers_to_release_the_dependency() -> Result<(), Invalid<&'static str>> {
    let records = BTreeMap::from([("network", recorded([], false)), ("server", recorded(["network"], false)), ("volume", recorded(["network"], false))]);
    let changes = [plan("network", Action::Remove, []), plan("server", Action::Remove, []), plan("volume", Action::Update, [])];
    let graph = Graph::new(changes, &records)?;
    assert_eq!(graph.waits(), BTreeMap::from([(&"network", BTreeMap::from([(&"server", Wait::Release), (&"volume", Wait::Release)])), (&"server", BTreeMap::new()), (&"volume", BTreeMap::new())]));
    assert_eq!(graph.last().map(|last| last.address), Some("network"));
    Ok(())
}

#[rstest]
#[case::two_apps_name_each_other([referring("api", Action::Create, ["web"]), referring("web", Action::Create, ["api"])], &[], &[])]
#[case::the_holder_is_removed_too([plan("api", Action::Remove, []), plan("web", Action::Remove, [])], &[("web", naming("api"))], &[("api", "web", Wait::Release)])]
#[case::removed_objects_name_each_other([plan("api", Action::Remove, []), plan("web", Action::Remove, [])], &[("api", naming("web")), ("web", naming("api"))], &[])]
#[case::one_lets_go_of_the_other([plan("api", Action::Remove, []), plan("web", Action::Update, [])], &[("api", naming("web")), ("web", naming("api"))], &[("api", "web", Wait::Release)])]
fn a_reference_orders_only_a_removal_behind_a_holder_that_lets_go(
    #[case] changes: [Change<&'static str>; 2],
    #[case] records: &[(&'static str, Record<&'static str>)],
    #[case] expected: &[(&str, &str, Wait)],
) -> Result<(), Invalid<&'static str>> {
    let graph = Graph::new(changes, records.iter().map(|(address, record)| (address, record)))?;
    let waits = graph.waits().into_iter().flat_map(|(address, waits)| waits.into_iter().map(move |(on, wait)| (*address, *on, wait))).collect::<Vec<_>>();
    assert_eq!(waits, expected);
    Ok(())
}

#[test]
fn a_reviewed_graph_accepts_only_progress_from_its_release() -> Result<(), Box<dyn core::error::Error>> {
    let release = Uuid::new_v4();
    let mut record = Record::default();
    let graph = Graph::new([plan("disk", Action::Create, [])], [])?;
    record.intend(&"disk", Action::Create, Value::Null, Value::Null, Some(release))?;
    record.complete(Outputs::default());
    assert!(graph.carries(release, &"disk", &record));
    assert!(!graph.carries(Uuid::nil(), &"disk", &record));
    let replacement = Change { basis: record.basis(), ..plan("disk", Action::Replace, []) };
    let replacing = Graph::new([replacement], [])?;
    let failed = Request {
        id: Uuid::new_v4(),
        release: Some(release),
        at: Timestamp::UNIX_EPOCH,
        action: Action::Replace,
        work: Value::Null,
        inputs: Outputs::default(),
        basis: record.basis(),
        outcome: Some(Outcome { at: Timestamp::UNIX_EPOCH, result: Err("no capacity".to_owned()) }),
        ..
    };
    record.abandoned.push(failed);
    assert!(replacing.carries(release, &"disk", &record));
    assert!(!graph.carries(release, &"disk", &record));
    let later = record.intend(&"disk", Action::Update, Value::Null, Value::Null, None)?;
    let snapshot = record.clone();
    let conflicting = record.intend(&"disk", Action::Remove, Value::Null, Value::Bool(true), Some(release));
    assert_matches!(conflicting, Err(ChangeError { address: "disk", request: Some(id), fault: Fault::Open }) if id == later);
    assert_eq!(record, snapshot);
    assert!(!replacing.carries(release, &"disk", &record));
    Ok(())
}

#[property_test]
fn selection_includes_transitive_dependencies_and_reports_affected_consumers(#[strategy = changes()] plan: Vec<Change<usize, Work>>, chosen: [bool; 10]) {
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
fn review_follows_unchanged_dependencies_and_totals_costs_by_currency() -> Result<(), Invalid<&'static str>> {
    let charge = |amount, currency: &str| Charge { amount, currency: currency.to_owned(), per: Some("month".to_owned()) };
    let disk = Change { cost: Some(vec![charge(Decimal::new(45, 1), "USD")]), ..plan("disk", Action::Create, []) };
    let image = plan("image", Action::Keep, ["disk"]);
    let server = |cost| Change { cost, ..plan("server", Action::Replace, ["image"]) };
    let priced = Graph::new([server(Some(vec![charge(Decimal::from(12), "USD"), charge(Decimal::from(3), "EUR")])), image.clone(), disk.clone()], [])?;
    assert_eq!(priced.waits().get(&"server"), Some(&BTreeMap::from([(&"disk", Wait::Success)])));
    assert_eq!(priced.cost(), Some(vec![charge(Decimal::from(3), "EUR"), charge(Decimal::new(165, 1), "USD")]));
    let excessive = server(Some(vec![charge(Decimal::MAX, "USD")]));
    assert_eq!(Graph::new([excessive, image.clone(), disk.clone()], [])?.cost(), None, "a total outside decimal range is unknown");
    assert_eq!(Graph::new([server(None), image, disk], [])?.cost(), None, "one unknown price leaves the total unknown");
    Ok(())
}
