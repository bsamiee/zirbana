use core::assert_matches;
use std::collections::BTreeSet;

use jiff::Timestamp;
use zirbana_document::names::Name;
use zirbana_state::error::{JournalConflict, StateFailure};
use zirbana_state::journal::{DatabaseIdentity, Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;

#[test]
fn a_seed_settles_only_from_its_own_container_and_database() -> Result<(), Box<dyn core::error::Error>> {
    let first = Timestamp::constant(1_795_592_607, 0);
    let restarted = Timestamp::constant(1_795_592_609, 0);
    let exited = Timestamp::constant(1_795_592_610, 0);
    let release = Revision::new(first);
    let next = Revision::new(restarted);
    let app = "app:portfolio".parse()?;
    let process = Name::try_new("seed")?;
    let machine = "machine:db-west".parse::<zirbana_document::identity::Id<{ zirbana_document::identity::Kind::Machine }>>()?;
    let original = OperationId { revision: release, target: OperationTarget::Seed { app, process, database: DatabaseIdentity { cluster: 7345, oid: 16_391 } }, action: OperationAction::Run };
    let replaced = OperationId {
        revision: next,
        target: OperationTarget::Seed { app: "app:portfolio".parse()?, process: Name::try_new("seed")?, database: DatabaseIdentity { cluster: 9521, oid: 16_391 } },
        action: OperationAction::Run,
    };
    let mut journal = Journal::default();
    let request = journal.intend(&original, first, Some(machine.clone()))?;
    let started = NativeReceipt::Task { container: "8ab7a421".into(), exit: None };
    journal.receive(&original, started.clone())?;
    assert_matches!(journal.complete(&original, NativeReceipt::Task { container: "234bb168".into(), exit: Some(0) }, exited),
        Err(StateFailure::Operation { id, issue: JournalConflict::Receipt }) if *id == original);
    let crashed = NativeReceipt::Task { container: "8ab7a421".into(), exit: Some(137) };
    assert_matches!(journal.complete(&original, crashed.clone(), exited),
        Err(StateFailure::Operation { id, issue: JournalConflict::Outcome }) if *id == original);
    let unfinished = journal.require(&original)?;
    assert_eq!((unfinished.receipts(), unfinished.outcome(), unfinished.completed_at()), (core::slice::from_ref(&started), None, None));

    journal.receive(&original, crashed.clone())?;
    let rejected = OperationOutcome::Rejected { reason: "seed exited with status 137".into() };
    journal.finish(&original, rejected.clone(), exited)?;
    let replacement = journal.intend(&replaced, restarted, None)?;
    assert_ne!(replacement, request, "a different database has its own seed request even when PostgreSQL reuses the database OID");
    let completed = NativeReceipt::Task { container: "234bb168".into(), exit: Some(0) };
    journal.complete(&replaced, completed.clone(), exited)?;
    journal.complete(&replaced, completed.clone(), restarted)?;
    assert_matches!(journal.finish(&replaced, rejected.clone(), exited),
        Err(StateFailure::Operation { id, issue: JournalConflict::Outcome }) if *id == replaced);

    let original_result = journal.latest(&original.target).map(|(id, operation)| (id, operation.request(), operation.outcome(), operation.receipts(), operation.responsible_machine(id)));
    assert_eq!(original_result, Some((&original, request, Some(&rejected), [started, crashed].as_slice(), Some(machine.name()))));
    let replacement_result = journal.latest(&replaced.target).map(|(id, operation)| (id, operation.request(), operation.outcome(), operation.receipts(), operation.completed_at()));
    assert_eq!(replacement_result, Some((&replaced, replacement, Some(&OperationOutcome::Applied), [completed].as_slice(), Some(exited))));
    assert_eq!(journal.for_revision(release).map(|(id, operation)| (id, operation.request())).collect::<Vec<_>>(), [(&original, request)]);
    assert_eq!(journal.unsettled().map(|(_, operation)| operation.request()).collect::<BTreeSet<_>>(), BTreeSet::new());
    Ok(())
}

#[test]
fn returning_to_an_earlier_route_records_the_last_observed_state_once() -> Result<(), Box<dyn core::error::Error>> {
    let at = Timestamp::constant(1_795_592_607, 0);
    let id = OperationId { revision: Revision::new(at), target: OperationTarget::Route("app.example.org".parse()?), action: OperationAction::Publish };
    let mut journal = Journal::default();
    let published = NativeReceipt::Route { state: serde_json::json!({"published": {"desired": ["192.0.2.1"]}}) };
    let partial = NativeReceipt::Route { state: serde_json::json!({"partial": ["a"]}) };
    journal.intend(&id, at, None)?;
    journal.receive(&id, published.clone())?;
    journal.receive(&id, partial.clone())?;
    journal.receive(&id, partial.clone())?;
    journal.complete(&id, published.clone(), at)?;
    journal.complete(&id, published.clone(), at)?;
    assert_matches!(journal.complete(&id, partial.clone(), at), Err(StateFailure::Operation { issue: JournalConflict::Receipt, .. }));
    let settled = journal.require(&id)?;
    assert_eq!(settled.receipts(), [published.clone(), partial, published]);
    assert_eq!(settled.outcome(), Some(&OperationOutcome::Applied));
    Ok(())
}
