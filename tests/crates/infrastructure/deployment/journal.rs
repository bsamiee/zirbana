use core::assert_matches;
use std::collections::BTreeMap;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_deployment::state::{DeploymentIdentity, Snapshot};
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

#[test]
fn returning_to_an_earlier_route_records_the_last_observed_state_once() -> Result<(), Box<dyn core::error::Error>> {
    let at = Timestamp::constant(1_795_592_607, 0);
    let id = OperationId { revision: Revision::new(at), target: OperationTarget::Ingress { machine: "machine:edge".parse()?, owner: "app:web".parse()? }, action: OperationAction::Publish };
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
fn replacing_a_release_rejects_its_work_alone() -> Result<(), Box<dyn core::error::Error>> {
    let (first, second) = (Timestamp::constant(1_795_592_607, 0), Timestamp::constant(1_795_592_707, 0));
    let mut state = Snapshot::default();
    let fingerprint = Fingerprint::of(&"checkout")?;
    let [prior, current] = [(1, first), (2, second)].map(|(id, at)| DeploymentIdentity { revision: Revision { at, id: Uuid::from_u128(id) }, fingerprint });
    let release = state.begin_release(prior.clone(), OperationAction::Apply, None, first)?;
    let of = |target, action| OperationId { revision: prior.revision, target, action };
    let machine = "machine:box".parse::<Id<{ Kind::Machine }>>()?;
    let host = of(OperationTarget::Machine(machine.clone()), OperationAction::Apply);
    let process = of(OperationTarget::Process { machine: machine.clone(), app: "app:web".parse()?, process: Name::try_new("web")?, replica: None }, OperationAction::Apply);
    let routes = of(OperationTarget::Ingress { machine, owner: "app:web".parse()? }, OperationAction::Publish);
    let release_request = state.journal().require(&release)?.request();
    let mut intend = |id: &OperationId| state.journal_mut().intend(id, first, None);
    let host_request = intend(&host)?;
    let process_request = intend(&process)?;
    let routes_request = intend(&routes)?;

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
    assert_eq!(open, [(routes_request, (&routes, [].as_slice())), (next_request, (&begun, [].as_slice()))].into());
    Ok(())
}
