use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use rstest::rstest;
use rust_decimal::Decimal;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Change, Charge, Graph, Input, Invalid, Output};
use zirbana_provisioning::record::{Record, Request};

use crate::{Node, change, changes, earlier, nodes};

// --- [FIXTURES] ------------------------------------------------------------------------

type Place = &'static str;

fn standing(dependencies: &[Place], protected: bool) -> Record<Place> {
    let mut record = Record::default();
    record.intend(Action::Create, serde_json::Value::Null, serde_json::Value::Null, None);
    record.complete(Outputs::default());
    Record { standing: record.standing.map(|request| Request { dependencies: dependencies.iter().copied().collect(), protected, ..request }), ..record }
}

fn needing(address: Place, action: Action, needs: &[Place]) -> Change<Place> { Change { dependencies: needs.iter().copied().collect(), ..change(address, action, ()) } }

fn reading(name: &str, r#type: fn(Place, String) -> Input<Place>) -> [Change<Place>; 2] {
    let made = Change { outputs: [("id".to_owned(), Output::of::<String>())].into(), ..change("disk", Action::Create, ()) };
    [made, Change { inputs: [("disk".to_owned(), r#type("disk", name.to_owned()))].into(), ..change("server", Action::Create, ()) }]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::one_address_twice(vec![needing("disk", Action::Create, &[]), needing("disk", Action::Update, &[])], &[], Invalid::Repeated("disk"))]
#[case::removal_of_what_is_protected(vec![needing("disk", Action::Remove, &[])], &[("disk", standing(&[], true))], Invalid::Protected("disk"))]
#[case::replacement_of_what_is_protected(vec![needing("disk", Action::Replace, &[])], &[("disk", standing(&[], true))], Invalid::Protected("disk"))]
#[case::a_need_nobody_changes(vec![needing("server", Action::Create, &["disk"])], &[], Invalid::Missing { change: "server", needs: "disk" })]
#[case::an_output_nobody_declares(reading("name", Input::of::<String>).into(), &[], Invalid::Undeclared { change: "server", input: "disk".to_owned() })]
#[case::an_output_of_another_type(reading("id", Input::of::<u32>).into(), &[], Invalid::Undeclared { change: "server", input: "disk".to_owned() })]
#[case::removal_under_a_consumer_who_stays(vec![needing("disk", Action::Remove, &[])], &[("disk", standing(&[], false)), ("server", standing(&["disk"], false))],
    Invalid::Stranded { removed: "disk", consumer: "server" })]
#[case::removal_under_a_consumer_who_still_needs_it(vec![needing("disk", Action::Remove, &[]), needing("server", Action::Update, &["disk"])], &[("server", standing(&["disk"], false))],
    Invalid::Stranded { removed: "disk", consumer: "server" })]
#[case::a_circle(vec![needing("disk", Action::Run, &["server"]), needing("server", Action::Run, &["disk"]), needing("zone", Action::Run, &["zone"])], &[],
    Invalid::Cycles(vec![["disk", "server"].into(), ["zone"].into()]))]
fn a_graph_nobody_could_run_is_refused_by_its_reason(#[case] changes: Vec<Change<Place>>, #[case] records: &[(Place, Record<Place>)], #[case] refusal: Invalid<Place>) {
    assert_eq!(Graph::new(changes, records.iter().map(|(address, record)| (address, record))), Err(refusal));
}

#[test]
fn a_removal_waits_for_every_recorded_consumer_to_let_go() -> Result<(), Invalid<Place>> {
    let records = [("network", standing(&[], false)), ("server", standing(&["network"], false)), ("volume", standing(&["network"], false))];
    let changes = [needing("network", Action::Remove, &[]), needing("server", Action::Remove, &[]), needing("volume", Action::Update, &[])];
    let graph = Graph::new(changes, records.iter().map(|(address, record)| (address, record)))?;
    assert_eq!(graph.waits(), BTreeMap::from([(&"network", BTreeSet::from([&"server", &"volume"])), (&"server", BTreeSet::new()), (&"volume", BTreeSet::new())]));
    assert_eq!(graph.last().map(|last| last.address), Some("network"));
    Ok(())
}

#[property_test]
fn a_selection_takes_what_it_needs_and_names_who_is_affected(#[strategy = nodes()] nodes: Vec<Node>, chosen: [bool; 10]) {
    let reached = |position: usize| {
        let grow =
            |met: &BTreeSet<usize>| Some(met.iter().filter_map(|near| Some(earlier(&nodes.get(*near)?.needs, *near))).flatten().chain(met.iter().copied()).collect()).filter(|grown| grown != met);
        iter::successors(Some(BTreeSet::from([position])), grow).last().unwrap_or_default()
    };
    let is_chosen = |position: usize| chosen.get(position) == Some(&true);
    let included = (0..nodes.len()).filter(|position| is_chosen(*position)).flat_map(reached).collect::<BTreeSet<_>>();
    let affected = (0..nodes.len()).filter(|position| !included.contains(position) && !reached(*position).is_disjoint(&included)).collect::<BTreeSet<_>>();
    let (graph, named) = Graph::new(changes(&nodes), [])?.select(|change| is_chosen(change.address));
    prop_assert_eq!((graph.iter().map(|change| change.address).collect::<BTreeSet<_>>(), named), (included, affected));
}

#[test]
fn a_review_shows_each_change_its_order_and_the_whole_cost() -> Result<(), Invalid<Place>> {
    let charge = |amount, currency: &str| Charge { amount, currency: currency.to_owned(), per: Some("month".to_owned()) };
    let disk = Change {
        cost: Some(vec![charge(Decimal::new(45, 1), "USD")]),
        outputs: [("id".to_owned(), Output::of::<String>())].into(),
        scope: Some("digitalocean".to_owned()),
        ..change("disk", Action::Create, Some("100 GiB"))
    };
    let image = Change { dependencies: ["disk"].into(), ..change("image", Action::Keep, None) };
    let server = |cost| Change { cost, dependencies: ["image"].into(), inputs: [("volume".to_owned(), Input::of::<String>("disk", "id"))].into(), ..change("server", Action::Replace, None) };
    let priced = Graph::new([server(Some(vec![charge(Decimal::from(12), "USD"), charge(Decimal::from(3), "EUR")])), image.clone(), disk.clone()], [])?;
    let review = r#"create disk in digitalocean, as it was requested
  "100 GiB"
  interruption: unknown, data: unknown, cost: 4.5 USD per month
replace server, as it was requested
  volume: `id` of disk
  interruption: unknown, data: unknown, cost: 12 USD per month, 3 EUR per month
  after: disk
total cost: 3 EUR per month, 16.5 USD per month
"#;
    assert_eq!(priced.to_string(), review);
    assert_eq!(Graph::new([server(None), image, disk], [])?.cost(), None, "one unknown price leaves the total unknown");
    Ok(())
}
