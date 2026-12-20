use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana_document::environment::Environment;
use zirbana_document::machine::{Capacity, Retirement, StorageDisposition};
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::VendorsError;
use zirbana_vendors::compute::PowerState;
use zirbana_vendors::compute::lifecycle::{Change, Completion, OwnedInstance, Receipt};
use zirbana_vendors::account::{Accounts, Provider};

use super::RemovalError;
use super::report::ProviderImpact;
use crate::DeploymentError;
use crate::remote::server::provider_scope;

// --- [OBSERVATION] ----------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
    let (target, origin) = owned(request, state)?;
    let provider = Provider::for_capacity(&request.capacity).ok_or(RemovalError::Provider)?;
    let storage = request.storage;
    if matches!(request.capacity, Capacity::Hostinger(_)) {
        return Err(RemovalError::Provider.into());
    }
    let volumes = state.volumes.iter().filter(|(_, machine)| *machine == request.machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let power = if accounts.retired(&request.capacity, target).await? { None } else {
        (!serving(request, state, origin) && !crate::ingress::occupied(state, &request.machine)?).then_some(()).ok_or(RemovalError::Clients)?;
        match (&request.capacity, storage) {
            (Capacity::Digitalocean(_) | Capacity::Incus(_), StorageDisposition::Retain) => return Err(RemovalError::RootStorage.into()),
            (_, StorageDisposition::Delete) if !volumes.is_empty() => return Err(RemovalError::DurableStorage { owners: volumes }.into()),
            _ => (),
        }
        let instance = accounts.locate(&request.capacity, target.id).await?;
        (instance.id == target.immutable_id && accounts.adopted(&request.capacity, target).await?).then_some(()).ok_or(RemovalError::ProviderIdentity)?;
        Some(instance.power)
    };
    Ok(ProviderImpact { provider, id: target.id.to_owned(), immutable_id: target.immutable_id.to_owned(), storage, volumes, power })
}

fn serving(request: &Retirement, state: &Snapshot, origin: Timestamp) -> bool {
    let mut active = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for (id, operation) in state.journal().iter().filter(|(_, operation)| operation.at() >= origin) {
        match (&id.target, id.action, operation.receipts().last()) {
            (OperationTarget::Process { machine, .. }, OperationAction::Apply, Some(NativeReceipt::Process { id: container, .. }))
                if machine == &request.machine
                    && (operation.outcome().is_none() || state.releases().any(|release| release.revision == id.revision)) =>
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
    request: &Retirement,
    accounts: &Accounts,
    planned: &ProviderImpact,
    claim: &mut Claim<'_>,
    (revision, deadline): (Revision, Instant),
) -> Result<OperationId, DeploymentError> {
    timeout_at(deadline, removing(request, accounts, planned, claim, revision)).await.map_err(|_| RemovalError::ProviderPending)?
}

async fn removing(
    request: &Retirement,
    accounts: &Accounts,
    planned: &ProviderImpact,
    claim: &mut Claim<'_>,
    revision: Revision,
) -> Result<OperationId, DeploymentError> {
    let (owned, origin) = owned(request, claim.state())?;
    let same = owned.id == planned.id && owned.immutable_id == planned.immutable_id && request.storage == planned.storage;
    same.then_some(()).ok_or(RemovalError::Drift)?;
    let target = OperationTarget::Machine(request.machine.clone());
    let (id, previous) = claim.state()
        .journal()
        .latest_where(&target, |id, operation| id.action == OperationAction::Retire && belongs(operation, owned, origin))
        .map_or_else(|| (OperationId { revision, target: target.clone(), action: OperationAction::Retire }, None), |(id, operation)| (id.clone(), Some(operation)));
    let retirement = retirement_receipt(previous, &planned.immutable_id, planned.storage, owned.allocation)?;
    let owned = OwnedInstance { id: &planned.id, immutable_id: &planned.immutable_id, allocation: owned.allocation };
    let capacity = &request.capacity;
    match (previous.and_then(Operation::outcome), planned.power) {
        (Some(OperationOutcome::Applied), None) => return Ok(id),
        (Some(OperationOutcome::Applied), Some(_)) => return Err(RemovalError::Drift.into()),
        _ => (),
    }
    let receipt = latest_receipt(previous.filter(|_| planned.power.is_some()))?;
    if planned.power.is_some() && receipt.is_none() {
        let stages = RetirementStages { request, accounts, owner: owned, origin, revision };
        stages.apply(claim, OperationAction::PowerOff, &retirement).await?;
        stages.apply(claim, OperationAction::Apply, &retirement).await?;
    }
    let submitted = claim.intend(&id, Timestamp::now(), Some(request.machine.clone())).await?;
    claim.receive(&id, retirement).await?;
    if planned.power.is_some() {
        let receipt = match receipt {
            Some(held) => Some(held),
            None => match accounts.change(capacity, owned, Change::Retire(planned.storage), submitted).await {
                Ok(native) => {
                    if let Some(response) = &native {
                        claim.receive(&id, NativeReceipt::ProviderAllocation { identity: planned.immutable_id.clone(), receipt: serde_json::to_value(response)? }).await?;
                    }
                    native
                }
                Err(error) => match accounts.retired(capacity, owned).await {
                    Ok(true) => None,
                    Ok(false) | Err(_) => return Err(error.into()),
                },
            },
        };
        let observe = async || {
            if accounts.retired(capacity, owned).await? { Ok(()) } else {
                if let Some(receipt) = receipt.as_ref() {
                    accounts.change_status(capacity, receipt).await?;
                }
                Err(RemovalError::ProviderPending)
            }
        };
        observe.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, RemovalError::ProviderPending)).await?;
    }
    settled(claim, &id).await?;
    Ok(id)
}

struct RetirementStages<'request> {
    request: &'request Retirement,
    accounts: &'request Accounts,
    owner: OwnedInstance<'request>,
    origin: Timestamp,
    revision: Revision,
}

impl RetirementStages<'_> {
    async fn apply(&self, claim: &mut Claim<'_>, action: OperationAction, policy: &NativeReceipt) -> Result<(), DeploymentError> {
        let target = OperationTarget::Retirement(self.request.machine.clone());
        let previous = claim.state().journal().latest_where(&target, |id, operation| id.action == action && belongs(operation, self.owner, self.origin));
        let id = match previous {
            Some((id, held)) => {
                if held.receipts().first().is_some_and(|recorded| recorded != policy) {
                    return Err(RemovalError::StorageChanged.into());
                }
                match held.outcome() {
                    Some(OperationOutcome::Applied) if action == OperationAction::PowerOff && !self.stopped().await? && id.revision != self.revision =>
                        OperationId { revision: self.revision, target, action },
                    Some(OperationOutcome::Applied) => return Ok(()),
                    _ => id.clone(),
                }
            }
            None => OperationId { revision: self.revision, target, action },
        };
        let native = latest_receipt(previous.filter(|(held, _)| *held == &id).map(|(_, held)| held))?;
        let attempt = claim.intend(&id, Timestamp::now(), Some(self.request.machine.clone())).await?;
        claim.receive(&id, policy.clone()).await?;
        if let Some(receipt) = native.as_ref() {
            self.awaited(receipt).await?;
            claim.require_current().await?;
        }
        match action {
            OperationAction::PowerOff => {
                if !self.stopped().await? {
                    let submitted = self.accounts.change(&self.request.capacity, self.owner, Change::Power(false), attempt).await;
                    match submitted {
                        Ok(receipt) => self.remember(claim, &id, receipt).await?,
                        Err(error) if self.stopped().await.unwrap_or(false) => tracing::debug!(%error, "provider reports the retired machine stopped"),
                        Err(error) => return Err(error.into()),
                    }
                    (async || self.stopped().await?.ok_or(RemovalError::ProviderPending.into()))
                        .retry(ExponentialBuilder::default().with_jitter().without_max_times())
                        .when(|error| matches!(error, DeploymentError::Retirement(error) if matches!(**error, RemovalError::ProviderPending)))
                        .await?;
                }
            }
            OperationAction::Apply => {
                loop {
                    match self.accounts.change(&self.request.capacity, self.owner, Change::PrepareRetirement(self.request.storage), attempt).await {
                        Ok(Some(receipt)) => self.remember(claim, &id, Some(receipt)).await?,
                        Ok(None) => break,
                        Err(error @ VendorsError::MissingInstance { .. }) => {
                            if self.accounts.retired(&self.request.capacity, self.owner).await.unwrap_or(false) {
                                break;
                            }
                            return Err(error.into());
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            _ => return Err(RemovalError::Drift.into()),
        }
        Ok(claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?)
    }

    async fn stopped(&self) -> Result<bool, DeploymentError> {
        let capacity = &self.request.capacity;
        match self.accounts.locate(capacity, self.owner.id).await {
            Ok(found) => {
                (found.id == self.owner.immutable_id).ok_or(RemovalError::ProviderIdentity)?;
                match found.can_resize(capacity) {
                    true => Ok(true),
                    false if found.power == PowerState::Unknown => self.accounts.retired(capacity, self.owner).await.map_err(Into::into),
                    false => Ok(false),
                }
            }
            Err(error @ VendorsError::MissingInstance { .. }) => match self.accounts.retired(capacity, self.owner).await {
                Ok(true) => Ok(true),
                _ => Err(error.into()),
            },
            Err(error) => Err(error.into()),
        }
    }

    async fn remember(&self, claim: &mut Claim<'_>, id: &OperationId, receipt: Option<Receipt>) -> Result<(), DeploymentError> {
        if let Some(receipt) = receipt {
            claim.receive(id, NativeReceipt::ProviderAllocation { identity: self.owner.immutable_id.to_owned(), receipt: serde_json::to_value(&receipt)? }).await?;
            self.awaited(&receipt).await?;
        }
        Ok(())
    }

    async fn awaited(&self, receipt: &Receipt) -> Result<(), DeploymentError> {
        (async || match self.accounts.change_status(&self.request.capacity, receipt).await? {
            Completion::Pending => Err(RemovalError::ProviderPending),
            Completion::Finished | Completion::Expired => Ok(()),
        })
        .retry(ExponentialBuilder::default().with_jitter().without_max_times())
        .when(|error| matches!(error, RemovalError::ProviderPending))
        .await?;
        Ok(())
    }
}

pub(crate) async fn repair(
    environment: &Environment,
    accounts: &Accounts,
    claim: &mut Claim<'_>,
    id: &OperationId,
) -> Result<bool, DeploymentError> {
    let (
        (OperationTarget::Machine(machine), OperationAction::Retire) | (OperationTarget::Retirement(machine), OperationAction::PowerOff | OperationAction::Apply)
        ) = (&id.target, id.action) else { return Ok(false)
    };
    let Some(request) = environment.retire_machines.iter().find(|request| &request.machine == machine) else { return Ok(false) };
    let (reference, identity, allocation, origin) = {
        let (target, origin) = owned(request, claim.state())?;
        (target.id.to_owned(), target.immutable_id.to_owned(), target.allocation, origin)
    };
    let target = OwnedInstance { id: &reference, immutable_id: &identity, allocation };
    let Some(entry) = claim.state().journal().get(id).filter(|operation| !operation.receipts().is_empty() && belongs(operation, target, origin)) else {
        return Ok(false);
    };
    if matches!(id.target, OperationTarget::Retirement(_)) {
        let retirement = retirement_receipt(Some(entry), target.immutable_id, request.storage, target.allocation)?;
        let stages = RetirementStages { request, accounts, owner: target, origin, revision: id.revision };
        stages.apply(claim, id.action, &retirement).await?;
        return Ok(claim.state().journal().get(id).and_then(Operation::outcome) == Some(&OperationOutcome::Applied));
    }
    let receipt = latest_receipt(Some(entry))?;
    if accounts.retired(&request.capacity, target).await? {
        return settled(claim, id).await.map(|()| true);
    }
    if let Some(receipt) = receipt.as_ref() {
        accounts.change_status(&request.capacity, receipt).await?;
    }
    Ok(false)
}

fn retirement_receipt(previous: Option<&Operation>, immutable_id: &str, storage: StorageDisposition, allocation: Option<Uuid>) -> Result<NativeReceipt, DeploymentError> {
    match previous.and_then(|operation| operation.receipts().first()) {
        Some(receipt @ NativeReceipt::Retirement { storage: recorded, .. }) if *recorded == storage => Ok(receipt.clone()),
        Some(_) => Err(RemovalError::StorageChanged.into()),
        None => Ok(NativeReceipt::Retirement { identity: immutable_id.to_owned(), storage, allocation }),
    }
}

fn latest_receipt(operation: Option<&Operation>) -> Result<Option<Receipt>, serde_path_to_error::Error<serde_json::Error>> {
    operation
        .into_iter()
        .flat_map(Operation::receipts)
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } => Some(serde_path_to_error::deserialize(receipt)),
            _ => None,
        })
        .transpose()
}

async fn settled(claim: &mut Claim<'_>, id: &OperationId) -> Result<(), DeploymentError> {
    Ok(claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?)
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

fn owned<'state>(request: &Retirement, state: &'state Snapshot) -> Result<(OwnedInstance<'state>, Timestamp), DeploymentError> {
    let Retirement { machine, capacity, provider_id, .. } = request;
    let record = state.servers.get(machine.name()).ok_or(RemovalError::ProviderIdentity)?;
    let (id, immutable_id) = record.id.as_deref().zip(record.immutable_id.as_deref()).ok_or(RemovalError::ProviderIdentity)?;
    (record.scope.is_some() && record.scope == provider_scope(capacity)? && id == provider_id).then_some(()).ok_or(RemovalError::ProviderIdentity)?;
    let origin = record
        .operation
        .as_ref()
        .filter(|source| matches!(source.action, OperationAction::Create | OperationAction::Adopt) && matches!(&source.target, OperationTarget::Machine(owner) if owner == machine))
        .and_then(|source| state.journal().get(source))
        .filter(|operation| operation.outcome() == Some(&OperationOutcome::Applied))
        .ok_or(RemovalError::ProviderIdentity)?;
    Ok((OwnedInstance { id, immutable_id, allocation: Some(origin.request()) }, origin.completed_at().unwrap_or(origin.at())))
}
