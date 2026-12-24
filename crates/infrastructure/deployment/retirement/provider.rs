use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana_accounts::{Identity, Lookup, Observation, Recorded, Resource, Standing, Supplier};
use zirbana_compute::machines::{Change, Machine, Power, PowerState};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};

use super::RemovalError;
use super::report::ProviderImpact;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{deletes_boot_disk, is_ordered, provider, retention};
use crate::provisioning::{Provisioning, Steps};
use crate::record::Deployed;
use crate::remote::server::{power_off, provider_scope};

// --- [VALUES] --------------------------------------------------------------------------

const UNMATCHED: &str = "the machine has no matching native allocation or adoption record for this account and location";

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot<Deployed>) -> Result<ProviderImpact, DeploymentError> {
    let (target, origin) = owned(request, state)?;
    let provider = provider(&request.capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let storage = request.storage;
    (!is_ordered(&request.capacity)).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let volumes = state.contents.volumes.iter().filter(|(_, machine)| *machine == request.machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let account = accounts.compute(&request.capacity, None).await?;
    let machines = account.machines();
    let power = if let Some(instance) = standing(machines, &target).await? {
        (!serving(request, state, origin) && !crate::ingress::occupied(state, &request.machine)?)
            .then_some(())
            .ok_or_else(|| RemovalError::refused("cannot retire a service while another workload could still be using it"))?;
        match storage {
            StorageDisposition::Retain if deletes_boot_disk(&request.capacity) => return Err(RemovalError::refused("the provider deletes the root disk when retiring this machine").into()),
            StorageDisposition::Delete if !volumes.is_empty() => return Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", "))).into()),
            _ => (),
        }
        machines.owns(&instance, target.owner).ok_or_else(|| RemovalError::refused(UNMATCHED))?;
        Some(instance.observed.power)
    } else {
        None
    };
    Ok(ProviderImpact { provider, id: target.identity.id, immutable_id: target.identity.immutable, storage, volumes, power })
}

async fn standing(machines: &dyn Supplier<Machine>, target: &Recorded) -> Result<Option<Observation<Machine>>, DeploymentError> {
    let found = machines.read(Lookup::Id(&target.identity.id)).await?.filter(|found| found.observed.power != PowerState::Deleted);
    let is_same = found.as_ref().is_none_or(|found| found.is(machines.provider(), &target.identity));
    Ok(is_same.then_some(found).ok_or_else(|| RemovalError::refused(UNMATCHED))?)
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

pub(super) async fn remove(request: &Retirement, accounts: &Accounts, planned: &ProviderImpact, run: &mut Provisioning<'_, '_>) -> Result<OperationId, DeploymentError> {
    let (owned, _) = owned(request, run.state())?;
    let same = (&owned.identity.id, &owned.identity.immutable) == (&planned.id, &planned.immutable_id) && request.storage == planned.storage;
    same.ok_or(RemovalError::Drift)?;
    let account = accounts.compute(&request.capacity, None).await?;
    if planned.power.is_some() && run.state().journal().unsettled_for(&OperationTarget::Machine(request.machine.clone()), OperationAction::Retire).is_none() {
        for action in [OperationAction::PowerOff, OperationAction::Apply] {
            let id = run.operation(&OperationTarget::Retirement(request.machine.clone()), action);
            advance(request, account.machines(), &owned, &id, run).await?;
        }
    }
    let id = run.operation(&OperationTarget::Machine(request.machine.clone()), OperationAction::Retire);
    advance(request, account.machines(), &owned, &id, run).await?;
    Ok(id)
}

async fn advance(request: &Retirement, machines: &dyn Supplier<Machine>, owned: &Recorded, id: &OperationId, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
    let kept = Change::Retain(retention(request.storage));
    let is_reached = |found: &Observation<Machine>, change| Machine::compare(found, change, machines.provider()) == Standing::Settled;
    let insists = run.halfway().filter(|_| id.action == OperationAction::PowerOff);
    let steps = Steps::of(
        async |_| standing(machines, owned).await,
        |found: Option<&Observation<Machine>>, _| {
            found.is_none_or(|found| match id.action {
                OperationAction::PowerOff => is_reached(found, &Change::Power(Power::Off)),
                OperationAction::Apply => is_reached(found, &kept),
                _ => false,
            })
        },
        async |found: Option<&Observation<Machine>>, attempt| {
            Ok(match id.action {
                OperationAction::PowerOff => power_off(machines, owned, insists, attempt).await,
                OperationAction::Apply => machines.change(owned, &kept, attempt).await,
                _ if found.is_some_and(|found| !is_reached(found, &kept)) => return Err(RemovalError::refused("the retention of its disks changed before its removal").into()),
                _ => machines.remove(owned, attempt).await,
            }?)
        },
        async |operation| machines.status(operation).await,
    );
    let intent = serde_json::to_value((&owned.identity.immutable, request.storage))?;
    let steps = Steps { machine: Some(request.machine.clone()), intent, repeats: id.action == OperationAction::Apply, insists, ..steps };
    Ok(run.converge(id, steps).await?.is_ready())
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationTarget::Machine(machine) | OperationTarget::Retirement(machine)) = &id.target else { return Ok(false) };
    let Some(request) = environment.retire_machines.iter().find(|request| &request.machine == machine) else { return Ok(false) };
    let (target, _) = owned(request, claim.state())?;
    let account = accounts.compute(&request.capacity, None).await?;
    let run = &mut Provisioning { claim, revision: id.revision, deadline: None };
    advance(request, account.machines(), &target, id, run).await
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot<Deployed>) -> bool {
    let target = OperationTarget::Machine(request.machine.clone());
    let lifetime =
        |id: &OperationId, held: &Operation| matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Retire) && held.outcome() == Some(&OperationOutcome::Applied);
    state.journal().latest_where(&target, lifetime).is_some_and(|(id, _)| id.action == OperationAction::Retire) && !state.contents.servers.contains_key(request.machine.name())
}

fn owned(request: &Retirement, state: &Snapshot<Deployed>) -> Result<(Recorded, Timestamp), DeploymentError> {
    let Retirement { machine, capacity, provider_id, .. } = request;
    let record = state.contents.servers.get(machine.name()).ok_or_else(|| RemovalError::refused(UNMATCHED))?;
    let (id, immutable_id) = record.id.as_deref().zip(record.immutable_id.as_deref()).ok_or_else(|| RemovalError::refused(UNMATCHED))?;
    (record.scope.is_some() && record.scope == provider_scope(capacity)? && id == provider_id).then_some(()).ok_or_else(|| RemovalError::refused(UNMATCHED))?;
    let origin = record
        .operation
        .as_ref()
        .filter(|source| matches!(source.action, OperationAction::Create | OperationAction::Adopt) && matches!(&source.target, OperationTarget::Machine(owner) if owner == machine))
        .and_then(|source| state.journal().get(source))
        .filter(|operation| operation.outcome() == Some(&OperationOutcome::Applied))
        .ok_or_else(|| RemovalError::refused(UNMATCHED))?;
    let identity = Identity { id: id.to_owned(), immutable: immutable_id.to_owned() };
    Ok((Recorded { identity, owner: Some(origin.request()) }, origin.completed_at().unwrap_or(origin.at())))
}
