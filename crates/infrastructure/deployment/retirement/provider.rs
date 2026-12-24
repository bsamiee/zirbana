use core::cell::Cell;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana_accounts::Observation;
use zirbana_compute::machines::{Change, MachineIdentity, Machines};
use zirbana_provisioning::change::Key;
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::RemovalError;
use super::report::ProviderImpact;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{deletes_boot_disk, is_ordered, provider, retention};
use crate::record::{Deployed, provisioning};
use crate::remote::server::{located, provider_scope};

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot<Deployed>) -> Result<ProviderImpact, DeploymentError> {
    let (target, origin) = owned(request, state)?;
    let provider = provider(&request.capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let storage = request.storage;
    (!is_ordered(&request.capacity)).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let volumes = state.contents.volumes.iter().filter(|(_, machine)| *machine == request.machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let machines = accounts.machines(&request.capacity, None).await?;
    let power = if machines.is_deleted(target).await? {
        None
    } else {
        (!serving(request, state, origin) && !crate::ingress::occupied(state, &request.machine)?)
            .then_some(())
            .ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
        match storage {
            StorageDisposition::Retain if deletes_boot_disk(&request.capacity) => return Err(RemovalError::refused("the provider deletes the root disk when retiring this machine").into()),
            StorageDisposition::Delete if !volumes.is_empty() => return Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", "))).into()),
            _ => (),
        }
        let instance = located(accounts, &request.capacity, target.id).await?;
        (instance.id == target.immutable && machines.is_adopted(target).await?)
            .then_some(())
            .ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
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

// --- [REMOVAL] -------------------------------------------------------------------------

pub(super) async fn remove(request: &Retirement, accounts: &Accounts, planned: &ProviderImpact, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Uuid, DeploymentError> {
    let state = run.journal.state();
    let (owned, _) = owned(request, &state)?;
    let same = (owned.id, owned.immutable) == (planned.id.as_str(), planned.immutable_id.as_str()) && request.storage == planned.storage;
    same.ok_or(RemovalError::Drift)?;
    let owned = MachineIdentity { id: &planned.id, immutable: &planned.immutable_id, owner: owned.owner };
    let machines = accounts.machines(&request.capacity, None).await?;
    if planned.power.is_some() && state.journal().unsettled_for(&OperationTarget::Machine(request.machine.clone()), OperationAction::Retire).is_none() {
        for action in [OperationAction::PowerOff, OperationAction::Apply] {
            advance(request, &machines, owned, (OperationTarget::Retirement(request.machine.clone()), action), run).await?;
        }
    }
    Ok(advance(request, &machines, owned, (OperationTarget::Machine(request.machine.clone()), OperationAction::Retire), run).await?.0)
}

async fn advance(
    request: &Retirement,
    machines: &Machines,
    owned: MachineIdentity<'_>,
    (address, action): (OperationTarget, OperationAction),
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<(Uuid, bool), DeploymentError> {
    let kept = Cell::new(false);
    let retiring = Reconciler::new(
        Repetition::Conditional,
        async |_| {
            if machines.is_deleted(owned).await? {
                return Ok(None);
            }
            let found = machines.read(owned.id).await?;
            found
                .as_ref()
                .is_none_or(|found| found.id == owned.immutable)
                .ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
            Ok(found.map(|found| Observation::new(owned.id, found.id.clone(), owned.owner, found.is_running(), found)))
        },
        |found, _| match action {
            OperationAction::PowerOff => found.is_none_or(|found| found.observed.is_stopped()),
            OperationAction::Apply => found.is_none() || kept.get(),
            _ => found.is_none(),
        },
        async |_, Attempt { request: attempt, .. }| {
            let submitted = match action {
                OperationAction::PowerOff => machines.update(owned, Change::Power(false), attempt).await,
                OperationAction::Apply => machines.update(owned, Change::DiskRetention(retention(request.storage)), attempt).await,
                _ => machines.delete(owned, retention(request.storage), attempt).await,
            }?;
            kept.set(submitted.operation.is_none());
            Ok::<_, DeploymentError>(submitted)
        },
        async |operation| machines.status(operation).await,
    );
    let intent = serde_json::to_value((owned.immutable, request.storage))?;
    let retiring = Reconciler { advances: action == OperationAction::Apply, ..retiring };
    let (id, reached) = retiring.converge(run, Key { address, action: action.into() }, intent.into()).await?;
    Ok((id, reached.is_ready()))
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationTarget::Machine(machine) | OperationTarget::Retirement(machine)) = &id.target else { return Ok(false) };
    let Some(request) = environment.retire_machines.iter().find(|request| &request.machine == machine) else { return Ok(false) };
    let (reference, immutable, owner) = {
        let (target, _) = owned(request, claim.state())?;
        (target.id.to_owned(), target.immutable.to_owned(), target.owner)
    };
    let machines = accounts.machines(&request.capacity, None).await?;
    let run = &provisioning(claim, id.revision, None);
    advance(request, &machines, MachineIdentity { id: &reference, immutable: &immutable, owner }, (id.target.clone(), id.action), run).await.map(|(_, retired)| retired)
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot<Deployed>) -> bool {
    let target = OperationTarget::Machine(request.machine.clone());
    let lifetime =
        |id: &OperationId, held: &Operation| matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Retire) && held.outcome() == Some(&OperationOutcome::Applied);
    state.journal().latest_where(&target, lifetime).is_some_and(|(id, _)| id.action == OperationAction::Retire) && !state.contents.servers.contains_key(request.machine.name())
}

fn owned<'state>(request: &Retirement, state: &'state Snapshot<Deployed>) -> Result<(MachineIdentity<'state>, Timestamp), DeploymentError> {
    let Retirement { machine, capacity, provider_id, .. } = request;
    let record = state.contents.servers.get(machine.name()).ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
    let (id, immutable_id) = record
        .id
        .as_deref()
        .zip(record.immutable_id.as_deref())
        .ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
    (record.scope.is_some() && record.scope == provider_scope(capacity)? && id == provider_id)
        .then_some(())
        .ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
    let origin = record
        .operation
        .as_ref()
        .filter(|source| matches!(source.action, OperationAction::Create | OperationAction::Adopt) && matches!(&source.target, OperationTarget::Machine(owner) if owner == machine))
        .and_then(|source| state.journal().get(source))
        .filter(|operation| operation.outcome() == Some(&OperationOutcome::Applied))
        .ok_or_else(|| RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location"))?;
    Ok((MachineIdentity { id, immutable: immutable_id, owner: Some(origin.request()) }, origin.completed_at().unwrap_or(origin.at())))
}
