use std::collections::BTreeMap;

use zirbana::reference::ProcessReference;
use zirbana_state::records::{Fingerprint, Revision};

use super::{RestoreError, Slot};
use crate::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn history(state: &Snapshot, revision: Revision) -> Option<(Revision, Revision)> {
    state.journal().get(&transition(revision))?.receipts().iter().find_map(|receipt| match receipt {
        NativeReceipt::Rollback { from, to } => Some((*from, *to)),
        _ => None,
    })
}

const fn transition(revision: Revision) -> OperationId { OperationId { revision, target: OperationTarget::Release, action: OperationAction::Rollback } }

pub(super) fn evidence(state: &Snapshot, revision: Revision) -> Result<Fingerprint, RestoreError> { guard(state, revision, true).ok_or(RestoreError::Infrastructure(revision)) }

pub(super) fn guard(state: &Snapshot, revision: Revision, applied_only: bool) -> Option<Fingerprint> {
    state
        .journal()
        .for_revision(revision)
        .filter(|(id, operation)| id.target == OperationTarget::Release && (!applied_only || operation.outcome() == Some(&OperationOutcome::Applied)))
        .flat_map(|(_, operation)| operation.receipts())
        .filter_map(|receipt| match receipt {
            NativeReceipt::ReleaseGuard { digest } => Some(*digest),
            _ => None,
        })
        .next_back()
}

pub(super) fn ingress_dispatched(state: &Snapshot, revision: Revision) -> bool {
    state.journal().for_revision(revision).any(|(id, entry)| matches!(id.target, OperationTarget::Ingress { .. }) && (!entry.receipts().is_empty() || entry.outcome().is_some()))
}

pub(super) fn slot(id: &OperationId) -> Option<Slot> {
    match &id.target {
        OperationTarget::Process { machine, app, process, replica } =>
            Some(Slot { machine: machine.clone(), process: ProcessReference { app: app.clone(), process: process.clone() }, replica: *replica }),
        _ => None,
    }
}

pub(super) fn workloads(state: &Snapshot, revision: Revision) -> BTreeMap<Slot, String> {
    state
        .journal()
        .for_revision(revision)
        .filter_map(|(id, operation)| match (&id.target, id.action, operation.receipts().last(), operation.outcome()) {
            (_, OperationAction::Apply, Some(NativeReceipt::Process { id: physical, .. }), Some(OperationOutcome::Applied)) => slot(id).map(|slot| (slot, physical.clone())),
            _ => None,
        })
        .collect()
}
