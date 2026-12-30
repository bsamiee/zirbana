use std::collections::BTreeMap;

use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::machine::Machine;
use zirbana::project::Document;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::Outcome;
use zirbana_compute::machines;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::Availability;
use zirbana_deployment::state::copies::{DataCopy, PublishedCopy};
use zirbana_deployment::state::replicas::Replicas;
use zirbana_deployment::state::work::continuity::{Load, LoadStage};
use zirbana_deployment::state::work::lifecycle::{MachineAddition, MachineChange};
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::{self, Infrastructure, Receipt, Supplied, Work};
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};

use crate::environments::{Checkout, holder};

// --- [FIXTURES] ------------------------------------------------------------------------

fn completed(mut record: Record<Infrastructure>, address: &Address, action: Action, (work, receipt): (Work, Option<Receipt>)) -> Outcome<Record<Infrastructure>> {
    record.intend(address, action, work, receipt, None)?;
    record.complete(Outputs::default());
    Ok(record)
}

fn ordered(machine: &Machine) -> Outcome<Record<Infrastructure>> {
    let object = ObjectReference::new::<machines::Machine>(Identity { id: "web-1".to_owned(), immutable: "web-1".to_owned() }, Some(Uuid::from_u128(7)));
    let mut record = Record::default();
    record.intend(&Address::from(&machine.id), Action::Create, MachineOrder::from(machine).into(), None, None)?;
    record.complete(Outputs::new(work::Outputs::Machine(Supplied { object, origin: Origin::Create, details: () })));
    Ok(record)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::never_ordered(None, Availability::Absent)]
#[case::added(Some(MachineAddition::Capacity.into()), Availability::Active)]
#[case::given_back(Some(MachineChange::Retirement.into()), Availability::Absent)]
#[case::whose_retirement_was_taken_back(Some(MachineChange::Retirement.into()), Availability::Active)]
fn a_member_of_a_pool_is_gone_only_once_it_has_no_server(#[case] last: Option<Work>, #[case] want: Availability) -> Outcome {
    let declared = read::<Machine>(br#"{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }"#)?;
    let machine = Machine { pool: Some("machine-pool:burst".parse()?), ..declared };
    let address = Address::from(&machine.id);
    let changed = last.map(|work| completed(Record::default(), &address.operation(), Action::Run, (work, None))).transpose()?;
    let server = (want == Availability::Active).then(|| ordered(&machine)).transpose()?;
    let mut state = Snapshot::default();
    state.records.extend(server.map(|record| (address.clone(), record)));
    state.operations.extend(changed.map(|record| (address, record)));
    assert_eq!(state.availability(&machine), want);
    Ok(())
}

#[rstest]
#[case::at_the_new_place("cluster:main", 1, Some(1), (false, false))]
#[case::at_the_former_place("machine:web", 1, Some(1), (true, true))]
#[case::at_the_new_place_once_the_release_is_over("cluster:main", 1, None, (false, false))]
#[case::at_the_former_place_once_the_release_is_over("machine:web", 1, None, (true, true))]
#[case::of_other_contents("cluster:main", 2, Some(1), (true, false))]
fn an_app_that_moves_with_the_same_contents_has_former_copies_at_its_former_place_alone(#[case] on: &str, #[case] release: u128, #[case] next: Option<u128>, #[case] want: (bool, bool)) -> Outcome {
    let release = Uuid::from_u128(release);
    let member = json!({
        "release": release, "settings": release, "fits": [release], "on": on, "since": Timestamp::UNIX_EPOCH, "copies": { "numbered": 1 },
        "drain": "5s", "id": "copy", "ports": {}, "service": { "state": "serving" },
    });
    let replicas = json!({ "desired": { "copies": 2, "since": Timestamp::UNIX_EPOCH, "cause": "declared" }, "places": { "cluster:main": 2 }, "members": { "sell": member } });
    let replicas = serde_path_to_error::deserialize::<_, Replicas>(replicas)?;
    let member = replicas.members.get("sell").ok_or("the copy is gone")?;
    assert_eq!((replicas.is_former(member, next.map(Uuid::from_u128)), replicas.left().next().is_some()), want, "whether the copy is former, and whether its process left the place");
    Ok(())
}

#[tokio::test]
async fn a_deployment_removes_a_container_and_leaves_what_others_record_about_it() -> Outcome {
    let (trial, search) = (Checkout::of(Document::new(literal!(Name, "shop")))?, "container:search".parse::<Address>()?);
    let running = completed(Record::default(), &search, Action::Create, (Work::None, None))?;
    let draining = completed(Record::default(), &search.operation(), Action::Run, (Work::None, None))?;
    trial.update(|state| (state.records.insert(search.clone(), running.clone()), state.operations.insert(search.clone(), draining.clone()))).await?;

    let deployment = trial.store.open(&trial.environment, Scope::everything().except([Segment::Operation]), &holder()).await?;
    let removed = completed(running, &search, Action::Remove, (Work::None, None))?;
    deployment.write(&search, removed).await?;
    deployment.release().await?;
    let state = trial.state().await?;
    assert_eq!((state.record(&search).map(Record::is_vacant), state.record(&search.operation())), (Some(true), Some(&draining)));
    Ok(())
}

#[tokio::test]
async fn a_finished_load_publishes_its_copy_once_and_not_on_each_later_write_of_its_record() -> Outcome {
    let (trial, id) = (Checkout::of(Document::new(literal!(Name, "shop")))?, Uuid::from_u128(7));
    let address = Address::from(Segment::Backup).child(Segment::Order(id));
    let published = PublishedCopy { resources: BTreeMap::new(), schedules: None, expires: None };
    let load = Load { id, resources: Vec::new(), databases: BTreeMap::new(), published: published.clone() };
    let mut record = completed(Record::default(), &address, Action::Run, (load.into(), Some(LoadStage::Forgetting { databases: BTreeMap::new(), cleared: BTreeMap::new() }.into())))?;

    let claim = trial.store.open(&trial.environment, Scope::everything(), &holder()).await?;
    claim.write(&address, record.clone()).await?;
    let copy = claim.update(|state| Ok::<_, StateFailure>(state.copy.take())).await?;
    record.protect(true);
    claim.write(&address, record).await?;
    claim.release().await?;
    assert_eq!((copy, trial.state().await?.copy), (Some(DataCopy::Published(published)), None));
    Ok(())
}
