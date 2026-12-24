use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::journal::{DatabaseIdentity, Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_deployment::state::{DeploymentIdentity, Snapshot};
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

#[test]
fn a_seed_settles_only_from_its_own_container_and_database() -> Result<(), Box<dyn core::error::Error>> {
    let first = Timestamp::constant(1_795_592_607, 0);
    let restarted = Timestamp::constant(1_795_592_609, 0);
    let exited = Timestamp::constant(1_795_592_610, 0);
    let release = Revision::new(first);
    let next = Revision::new(restarted);
    let app = "app:portfolio".parse()?;
    let process = Name::try_new("seed")?;
    let machine = "machine:db-west".parse::<Id<{ Kind::Machine }>>()?;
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
        Err(StateFailure::Conflict { subject, .. }) if subject == original.to_string());
    let crashed = NativeReceipt::Task { container: "8ab7a421".into(), exit: Some(137) };
    assert_matches!(journal.complete(&original, crashed.clone(), exited),
        Err(StateFailure::Conflict { subject, .. }) if subject == original.to_string());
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
        Err(StateFailure::Conflict { subject, .. }) if subject == replaced.to_string());

    let original_result =
        journal.latest_where(&original.target, |_, _| true).map(|(id, operation)| (id, operation.request(), operation.outcome(), operation.receipts(), operation.responsible_machine(id)));
    assert_eq!(original_result, Some((&original, request, Some(&rejected), [started, crashed].as_slice(), Some(machine.name()))));
    let replacement_result = journal.latest_where(&replaced.target, |_, _| true).map(|(id, operation)| (id, operation.request(), operation.outcome(), operation.receipts(), operation.completed_at()));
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
    assert_matches!(journal.complete(&id, partial.clone(), at), Err(StateFailure::Conflict { .. }));
    let settled = journal.require(&id)?;
    assert_eq!(settled.receipts(), [published.clone(), partial, published]);
    assert_eq!(settled.outcome(), Some(&OperationOutcome::Applied));
    Ok(())
}

#[test]
fn replacing_a_release_rejects_its_work_and_keeps_provider_requests_open() -> Result<(), Box<dyn core::error::Error>> {
    let (first, second) = (Timestamp::constant(1_795_592_607, 0), Timestamp::constant(1_795_592_707, 0));
    let accepted = NativeReceipt::ProviderOperation { locator: "droplet-actions/20748".into(), operation: serde_json::json!({"id": 20748, "status": "in-progress"}) };
    let mut state = Snapshot::default();
    let fingerprint = Fingerprint::of(&"checkout")?;
    let [prior, current] = [(1, first), (2, second)].map(|(id, at)| DeploymentIdentity { revision: Revision { at, id: Uuid::from_u128(id) }, fingerprint });
    let release = state.begin_release(prior.clone(), OperationAction::Apply, None, first)?;
    let of = |target, action| OperationId { revision: prior.revision, target, action };
    let machine = "machine:box".parse::<Id<{ Kind::Machine }>>()?;
    let host = of(OperationTarget::Machine(machine.clone()), OperationAction::Apply);
    let process = of(OperationTarget::Process { machine: machine.clone(), app: "app:web".parse()?, process: Name::try_new("web")?, replica: None }, OperationAction::Apply);
    let network = of(OperationTarget::VirtualNetwork(Name::try_new("main")?), OperationAction::Create);
    let created = of(OperationTarget::Machine(machine), OperationAction::Create);
    let release_request = state.journal().require(&release)?.request();
    let mut intend = |id: &OperationId| state.journal_mut().intend(id, first, None);
    let host_request = intend(&host)?;
    let process_request = intend(&process)?;
    let network_request = intend(&network)?;
    let create_request = intend(&created)?;
    state.journal_mut().receive(&created, accepted.clone())?;

    let begun = state.begin_release(current.clone(), OperationAction::Apply, None, second)?;
    assert_eq!((state.pending(), state.applied(), &begun), (Some(&current), None, &OperationId { revision: current.revision, target: OperationTarget::Release, action: OperationAction::Apply }));
    let rejected = state
        .journal()
        .iter()
        .filter(|(_, operation)| matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
        .map(|(id, operation)| (operation.request(), (id, operation.completed_at())))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(rejected, [(release_request, (&release, Some(second))), (host_request, (&host, Some(second))), (process_request, (&process, Some(second)))].into());
    let open = state.journal().unsettled().map(|(id, operation)| (operation.request(), (id, operation.receipts()))).collect::<BTreeMap<_, _>>();
    let next_request = state.journal().require(&begun)?.request();
    assert_eq!(open, [(network_request, (&network, [].as_slice())), (create_request, (&created, [accepted.clone()].as_slice())), (next_request, (&begun, [].as_slice()))].into());
    Ok(())
}
