use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana_accounts::Progress;
use zirbana_compute::Submission;
use zirbana_compute::machines::{Change, MachineIdentity, Machines, PowerState};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use super::RemovalError;
use super::report::ProviderImpact;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{provider, retention};
use crate::record::Deployed;
use crate::remote::server::{located, provider_scope};

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot<Deployed>) -> Result<ProviderImpact, DeploymentError> {
    let (target, origin) = owned(request, state)?;
    let provider = provider(&request.capacity).ok_or(RemovalError::Provider)?;
    let storage = request.storage;
    if matches!(request.capacity, Capacity::Hostinger(_)) {
        return Err(RemovalError::Provider.into());
    }
    let volumes = state.contents.volumes.iter().filter(|(_, machine)| *machine == request.machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let machines = accounts.machines(&request.capacity, None).await?;
    let power = if machines.is_deleted(target).await? {
        None
    } else {
        (!serving(request, state, origin) && !crate::ingress::occupied(state, &request.machine)?).then_some(()).ok_or(RemovalError::Clients)?;
        match (&request.capacity, storage) {
            (Capacity::Digitalocean(_) | Capacity::Incus(_), StorageDisposition::Retain) => return Err(RemovalError::RootStorage.into()),
            (_, StorageDisposition::Delete) if !volumes.is_empty() => return Err(RemovalError::DurableStorage { owners: volumes }.into()),
            _ => (),
        }
        let instance = located(accounts, &request.capacity, target.id).await?;
        (instance.id == target.immutable && machines.is_adopted(target).await?).then_some(()).ok_or(RemovalError::ProviderIdentity)?;
        Some(instance.power)
    };
    Ok(ProviderImpact { provider, id: target.id.to_owned(), immutable_id: target.immutable.to_owned(), storage, volumes, power })
}

fn serving(request: &Retirement, state: &Snapshot<Deployed>, origin: Timestamp) -> bool {
    let mut active = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for (id, operation) in state.journal().iter().filter(|(_, operation)| operation.at() >= origin) {
        match (&id.target, id.action, operation.receipts().last()) {
            (OperationTarget::Process { machine, .. }, OperationAction::Apply, Some(NativeReceipt::Process { id: container, .. }))
                if machine == &request.machine && (operation.outcome().is_none() || state.releases().any(|release| release.revision == id.revision)) =>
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn remove(
    request: &Retirement,
    accounts: &Accounts,
    planned: &ProviderImpact,
    claim: &mut Claim<'_, Deployed>,
    (revision, deadline): (Revision, Instant),
) -> Result<OperationId, DeploymentError> {
    timeout_at(deadline, removing(request, accounts, planned, claim, revision)).await.map_err(|_| RemovalError::ProviderPending)?
}

async fn removing(request: &Retirement, accounts: &Accounts, planned: &ProviderImpact, claim: &mut Claim<'_, Deployed>, revision: Revision) -> Result<OperationId, DeploymentError> {
    let (owned, origin) = owned(request, claim.state())?;
    let same = (owned.id, owned.immutable) == (planned.id.as_str(), planned.immutable_id.as_str()) && request.storage == planned.storage;
    same.then_some(()).ok_or(RemovalError::Drift)?;
    let target = OperationTarget::Machine(request.machine.clone());
    let (id, previous) = claim
        .state()
        .journal()
        .latest_where(&target, |id, operation| id.action == OperationAction::Retire && belongs(operation, owned, origin))
        .map_or_else(|| (OperationId { revision, target: target.clone(), action: OperationAction::Retire }, None), |(id, operation)| (id.clone(), Some(operation)));
    let retirement = retirement_receipt(previous, &planned.immutable_id, planned.storage, owned.owner)?;
    let owned = MachineIdentity { id: &planned.id, immutable: &planned.immutable_id, owner: owned.owner };
    let machines = accounts.machines(&request.capacity, None).await?;
    match (previous.and_then(Operation::outcome), planned.power) {
        (Some(OperationOutcome::Applied), None) => return Ok(id),
        (Some(OperationOutcome::Applied), Some(_)) => return Err(RemovalError::Drift.into()),
        _ => (),
    }
    let receipt = latest_receipt(previous.filter(|_| planned.power.is_some()))?;
    if planned.power.is_some() && receipt.is_none() {
        let stages = RetirementStages { request, machines: &machines, owner: owned, origin, revision };
        stages.apply(claim, OperationAction::PowerOff, &retirement).await?;
        stages.apply(claim, OperationAction::Apply, &retirement).await?;
    }
    let submitted = claim.intend(&id, Timestamp::now(), Some(request.machine.clone())).await?;
    claim.receive(&id, retirement).await?;
    if planned.power.is_some() {
        let receipt = match receipt {
            Some(held) => Some(held),
            None => match machines.delete(owned, retention(planned.storage), submitted).await {
                Ok(response) => {
                    claim.receive(&id, NativeReceipt::ProviderAllocation { identity: planned.immutable_id.clone(), receipt: serde_json::to_value(&response)? }).await?;
                    Some(response)
                }
                Err(error) => match machines.is_deleted(owned).await {
                    Ok(true) => None,
                    Ok(false) | Err(_) => return Err(error.into()),
                },
            },
        };
        let observe = async || {
            if machines.is_deleted(owned).await? {
                Ok(())
            } else {
                if let Some(operation) = receipt.as_ref().and_then(|receipt| receipt.operation.as_ref()) {
                    machines.status(operation).await?;
                }
                Err(RemovalError::ProviderPending)
            }
        };
        observe.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, RemovalError::ProviderPending)).await?;
    }
    settled(claim, request.machine.name(), &id).await?;
    Ok(id)
}

struct RetirementStages<'request> {
    request: &'request Retirement,
    machines: &'request Machines,
    owner: MachineIdentity<'request>,
    origin: Timestamp,
    revision: Revision,
}

impl RetirementStages<'_> {
    async fn apply(&self, claim: &mut Claim<'_, Deployed>, action: OperationAction, policy: &NativeReceipt) -> Result<(), DeploymentError> {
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
            OperationAction::PowerOff =>
                if !self.stopped().await? {
                    match self.machines.update(self.owner, Change::Power(false), attempt).await {
                        Ok(submitted) => self.remember(claim, &id, submitted).await?,
                        Err(error) if self.stopped().await.unwrap_or(false) => tracing::debug!(%error, "provider reports the retired machine stopped"),
                        Err(error) => return Err(error.into()),
                    }
                    (async || self.stopped().await?.ok_or(RemovalError::ProviderPending.into()))
                        .retry(ExponentialBuilder::default().with_jitter().without_max_times())
                        .when(|error| matches!(error, DeploymentError::Retirement(error) if matches!(**error, RemovalError::ProviderPending)))
                        .await?;
                },
            OperationAction::Apply => loop {
                match self.machines.update(self.owner, Change::DiskRetention(retention(self.request.storage)), attempt).await {
                    Ok(submitted) if submitted.operation.is_some() => self.remember(claim, &id, submitted).await?,
                    Ok(_) => break,
                    Err(error) if error.rejected() && self.machines.is_deleted(self.owner).await.unwrap_or(false) => {
                        tracing::debug!(%error, "provider reports the retired machine deleted");
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            },
            _ => return Err(RemovalError::Drift.into()),
        }
        Ok(claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?)
    }

    async fn stopped(&self) -> Result<bool, DeploymentError> {
        match self.machines.read(self.owner.id).await? {
            Some(found) => {
                (found.id == self.owner.immutable).ok_or(RemovalError::ProviderIdentity)?;
                match found.power {
                    PowerState::Unknown | PowerState::Deleting => Ok(self.machines.is_deleted(self.owner).await?),
                    power => Ok(power == PowerState::Stopped),
                }
            }
            None => Ok(self.machines.is_deleted(self.owner).await?),
        }
    }

    async fn remember(&self, claim: &mut Claim<'_, Deployed>, id: &OperationId, submitted: Submission) -> Result<(), DeploymentError> {
        if submitted.operation.is_some() {
            claim.receive(id, NativeReceipt::ProviderAllocation { identity: self.owner.immutable.to_owned(), receipt: serde_json::to_value(&submitted)? }).await?;
            self.awaited(&submitted).await?;
        }
        Ok(())
    }

    async fn awaited(&self, submitted: &Submission) -> Result<(), DeploymentError> {
        let Some(operation) = &submitted.operation else { return Ok(()) };
        (async || match self.machines.status(operation).await? {
            Progress::Pending => Err(RemovalError::ProviderPending),
            Progress::Finished | Progress::Expired => Ok(()),
        })
        .retry(ExponentialBuilder::default().with_jitter().without_max_times())
        .when(|error| matches!(error, RemovalError::ProviderPending))
        .await?;
        Ok(())
    }
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let ((OperationTarget::Machine(machine), OperationAction::Retire) | (OperationTarget::Retirement(machine), OperationAction::PowerOff | OperationAction::Apply)) = (&id.target, id.action) else {
        return Ok(false);
    };
    let Some(request) = environment.retire_machines.iter().find(|request| &request.machine == machine) else { return Ok(false) };
    let (reference, identity, allocation, origin) = {
        let (target, origin) = owned(request, claim.state())?;
        (target.id.to_owned(), target.immutable.to_owned(), target.owner, origin)
    };
    let target = MachineIdentity { id: &reference, immutable: &identity, owner: allocation };
    let machines = accounts.machines(&request.capacity, None).await?;
    let Some(entry) = claim.state().journal().get(id).filter(|operation| !operation.receipts().is_empty() && belongs(operation, target, origin)) else {
        return Ok(false);
    };
    if matches!(id.target, OperationTarget::Retirement(_)) {
        let retirement = retirement_receipt(Some(entry), target.immutable, request.storage, target.owner)?;
        let stages = RetirementStages { request, machines: &machines, owner: target, origin, revision: id.revision };
        stages.apply(claim, id.action, &retirement).await?;
        return Ok(claim.state().journal().get(id).and_then(Operation::outcome) == Some(&OperationOutcome::Applied));
    }
    let receipt = latest_receipt(Some(entry))?;
    if machines.is_deleted(target).await? {
        return settled(claim, request.machine.name(), id).await.map(|()| true);
    }
    if let Some(operation) = receipt.as_ref().and_then(|receipt| receipt.operation.as_ref()) {
        machines.status(operation).await?;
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

fn latest_receipt(operation: Option<&Operation>) -> Result<Option<Submission>, serde_path_to_error::Error<serde_json::Error>> {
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

async fn settled(claim: &mut Claim<'_, Deployed>, machine: &Name, id: &OperationId) -> Result<(), DeploymentError> {
    let retired = claim.update(|state| {
        state.contents.servers.remove(machine);
        state.contents.hosts.remove(machine);
        state.journal_mut().complete(id, NativeReceipt::Removed, Timestamp::now())
    });
    Ok(retired.await?)
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot<Deployed>) -> bool {
    let target = OperationTarget::Machine(request.machine.clone());
    let lifetime =
        |id: &OperationId, held: &Operation| matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Retire) && held.outcome() == Some(&OperationOutcome::Applied);
    state.journal().latest_where(&target, lifetime).is_some_and(|(id, _)| id.action == OperationAction::Retire)
}

fn belongs(operation: &Operation, target: MachineIdentity<'_>, origin: Timestamp) -> bool {
    !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. }))
        && match operation.receipts().first() {
            Some(NativeReceipt::Retirement { identity, allocation, .. }) =>
                identity == target.immutable && allocation.map_or_else(|| operation.at() >= origin, |allocation| Some(allocation) == target.owner),
            None => operation.outcome().is_none() && operation.at() >= origin,
            Some(_) => false,
        }
}

fn owned<'state>(request: &Retirement, state: &'state Snapshot<Deployed>) -> Result<(MachineIdentity<'state>, Timestamp), DeploymentError> {
    let Retirement { machine, capacity, provider_id, .. } = request;
    let record = state.contents.servers.get(machine.name()).ok_or(RemovalError::ProviderIdentity)?;
    let (id, immutable_id) = record.id.as_deref().zip(record.immutable_id.as_deref()).ok_or(RemovalError::ProviderIdentity)?;
    (record.scope.is_some() && record.scope == provider_scope(capacity)? && id == provider_id).then_some(()).ok_or(RemovalError::ProviderIdentity)?;
    let origin = record
        .operation
        .as_ref()
        .filter(|source| matches!(source.action, OperationAction::Create | OperationAction::Adopt) && matches!(&source.target, OperationTarget::Machine(owner) if owner == machine))
        .and_then(|source| state.journal().get(source))
        .filter(|operation| operation.outcome() == Some(&OperationOutcome::Applied))
        .ok_or(RemovalError::ProviderIdentity)?;
    Ok((MachineIdentity { id, immutable: immutable_id, owner: Some(origin.request()) }, origin.completed_at().unwrap_or(origin.at())))
}
