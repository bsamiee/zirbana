use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_document::environment::Environment;
use zirbana_document::machine::{Capacity, RetireMachine, StorageDisposition};
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::compute::lifecycle::{Change, OwnedInstance, Receipt};
use zirbana_vendors::account::{Accounts, Provider};

use super::RetirementError;
use super::report::ProviderImpact;
use crate::error::DeploymentError;
use crate::remote::server::provider_scope;

// --- [OBSERVATION] ----------------------------------------------------------------------

pub(super) async fn observe(request: &RetireMachine, accounts: &Accounts<'_>, state: &EnvironmentState) -> Result<ProviderImpact, DeploymentError> {
    let (target, origin) = owned(request, state)?;
    let provider = Provider::for_capacity(&request.capacity).ok_or(RetirementError::Provider)?;
    let storage = request.storage;
    let volumes = state.volumes.iter().filter(|(_, machine)| *machine == request.machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let power = match accounts.retired(&request.capacity, target).await? {
        true => None,
        false => {
            (!serving(request, state, origin) && !crate::ingress::occupied(state, &request.machine)?).then_some(()).ok_or(RetirementError::Clients)?;
            match (&request.capacity, storage) {
                (Capacity::Digitalocean(_) | Capacity::Incus(_), StorageDisposition::Retain) => return Err(RetirementError::RootStorage.into()),
                (_, StorageDisposition::Delete) if !volumes.is_empty() => return Err(RetirementError::DurableStorage { owners: volumes }.into()),
                _ => (),
            }
            let instance = accounts.locate(&request.capacity, target.id).await?;
            (instance.id == target.immutable_id && accounts.adopted(&request.capacity, target).await?).then_some(()).ok_or(RetirementError::ProviderIdentity)?;
            Some(instance.power)
        }
    };
    Ok(ProviderImpact { provider, id: target.id.to_owned(), immutable_id: target.immutable_id.to_owned(), storage, volumes, power })
}

fn serving(request: &RetireMachine, state: &EnvironmentState, origin: Timestamp) -> bool {
    let mut active = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for (id, operation) in state.journal().iter().filter(|(_, operation)| operation.at() >= origin) {
        match (&id.target, id.action, operation.receipts().last()) {
            (OperationTarget::Process { machine, .. }, OperationAction::Apply, Some(NativeReceipt::Process { id: container, .. }))
                if machine == &request.machine
                    && (operation.outcome().is_none() || state.applied.iter().chain(&state.pending).any(|release| release.revision == id.revision)) =>
            {
                active.insert(container);
            }
            (OperationTarget::Container { machine, identity, .. }, OperationAction::Retire, Some(NativeReceipt::Removed)) if machine == &request.machine => {
                removed.insert(identity);
            }
            _ => (),
        }
    }
    !active.is_subset(&removed)
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn remove(
    request: &RetireMachine,
    accounts: &Accounts<'_>,
    planned: &ProviderImpact,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    revision: Revision,
) -> Result<OperationId, DeploymentError> {
    let (owned, origin) = owned(request, state)?;
    let same = owned.id == planned.id && owned.immutable_id == planned.immutable_id && request.storage == planned.storage;
    same.then_some(()).ok_or(RetirementError::Drift)?;
    let target = OperationTarget::Machine(request.machine.clone());
    let (id, previous) = state
        .journal()
        .iter()
        .filter(|(id, operation)| id.target == target && id.action == OperationAction::Retire && belongs(operation, owned, origin))
        .max_by_key(|(_, operation)| operation.at())
        .map_or_else(|| (OperationId { revision, target: target.clone(), action: OperationAction::Retire }, None), |(id, operation)| (id.clone(), Some(operation)));
    let retirement = match previous.and_then(|operation| operation.receipts().first()) {
        Some(receipt @ NativeReceipt::Retirement { storage, .. }) if *storage == planned.storage => receipt.clone(),
        Some(_) => return Err(RetirementError::StorageChanged.into()),
        None => NativeReceipt::Retirement { identity: planned.immutable_id.clone(), storage: planned.storage, allocation: owned.allocation },
    };
    let owned = OwnedInstance { id: &planned.id, immutable_id: &planned.immutable_id, allocation: owned.allocation };
    let capacity = &request.capacity;
    match (previous.and_then(Operation::outcome), planned.power) {
        (Some(OperationOutcome::Applied), None) => return Ok(id),
        (Some(OperationOutcome::Applied), Some(_)) => return Err(RetirementError::Drift.into()),
        _ => (),
    }
    let receipt = previous
        .filter(|_| planned.power.is_some())
        .into_iter()
        .flat_map(Operation::receipts)
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } => Some(Receipt::deserialize(receipt)),
            _ => None,
        })
        .transpose()?;
    let submitted = lock.intend(state, &id, Timestamp::now(), Some(request.machine.clone())).await?;
    lock.receive(state, &id, retirement).await?;
    if planned.power.is_some() {
        let receipt = match receipt {
            Some(held) => Some(held),
            None => match accounts.change(capacity, owned, Change::Retire(planned.storage), submitted).await {
                Ok(receipt) => {
                    if let Some(response) = &receipt {
                        lock.receive(state, &id, NativeReceipt::ProviderAllocation { identity: planned.immutable_id.clone(), receipt: serde_json::to_value(response)? }).await?;
                    }
                    receipt
                }
                Err(error) => match accounts.retired(capacity, owned).await {
                    Ok(true) => None,
                    Ok(false) | Err(_) => return Err(RetirementError::Allocation(error).into()),
                },
            },
        };
        let observe = async || {
            match accounts.retired(capacity, owned).await? {
                true => Ok(()),
                false => {
                    if let Some(receipt) = receipt.as_ref() {
                        accounts.change_status(capacity, receipt).await?;
                    }
                    Err(RetirementError::ProviderPending)
                }
            }
        };
        observe.retry(ExponentialBuilder::default().with_jitter()).when(|error| matches!(error, RetirementError::ProviderPending)).await?;
    }
    settled(state, lock, &id).await?;
    Ok(id)
}

pub(crate) async fn repair(
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    id: &OperationId,
) -> Result<bool, DeploymentError> {
    let (OperationTarget::Machine(machine), OperationAction::Retire) = (&id.target, id.action) else { return Ok(false) };
    let Some(request) = environment.retire_machines.iter().find(|request| &request.machine == machine) else { return Ok(false) };
    let (target, origin) = owned(request, state)?;
    let admitted = state.journal().get(id).is_some_and(|operation| !operation.receipts().is_empty() && belongs(operation, target, origin));
    match admitted && accounts.retired(&request.capacity, target).await? {
        true => settled(state, lock, id).await.map(|()| true),
        false => Ok(false),
    }
}

async fn settled(state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>, id: &OperationId) -> Result<(), DeploymentError> {
    lock.receive(state, id, NativeReceipt::Removed).await?;
    Ok(lock.finish(state, id, OperationOutcome::Applied, Timestamp::now()).await?)
}

fn belongs(operation: &Operation, target: OwnedInstance<'_>, origin: Timestamp) -> bool {
    !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })) && match operation.receipts().first() {
        Some(NativeReceipt::Retirement { identity, allocation, .. }) => {
            identity == target.immutable_id && allocation.map_or_else(|| operation.at() >= origin, |allocation| Some(allocation) == target.allocation)
        }
        None => operation.outcome().is_none() && operation.at() >= origin,
        Some(_) => false,
    }
}

fn owned<'state>(request: &RetireMachine, state: &'state EnvironmentState) -> Result<(OwnedInstance<'state>, Timestamp), DeploymentError> {
    let RetireMachine { machine, capacity, provider_id, .. } = request;
    let record = state.servers.get(machine.name()).ok_or(RetirementError::ProviderIdentity)?;
    let (id, immutable_id) = record.id.as_deref().zip(record.immutable_id.as_deref()).ok_or(RetirementError::ProviderIdentity)?;
    (record.scope.is_some() && record.scope == provider_scope(capacity)? && id == provider_id).then_some(()).ok_or(RetirementError::ProviderIdentity)?;
    let origin = record
        .operation
        .as_ref()
        .filter(|id| matches!(id.action, OperationAction::Create | OperationAction::Adopt) && matches!(&id.target, OperationTarget::Machine(owner) if owner == machine))
        .and_then(|id| state.journal().get(id))
        .filter(|operation| operation.outcome() == Some(&OperationOutcome::Applied))
        .ok_or(RetirementError::ProviderIdentity)?;
    Ok((OwnedInstance { id, immutable_id, allocation: Some(origin.request()) }, origin.completed_at().unwrap_or(origin.at())))
}
