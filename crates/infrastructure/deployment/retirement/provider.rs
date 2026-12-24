use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::reference::Address;
use zirbana_accounts::Recorded;
use zirbana_provisioning::graph::Action;

use super::RemovalError;
use super::report::ProviderImpact;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{deletes_boot_disk, is_ordered, provider};
use crate::journal::{NativeReceipt, OperationAction, OperationTarget};
use crate::machines::servers::{SCOPE, provider_scope, standing};
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

const UNMATCHED: &str = "the machine has no matching native allocation or adoption record for this account and location";

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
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

fn serving(request: &Retirement, state: &Snapshot, origin: Timestamp) -> bool {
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

// --- [OWNERSHIP] -----------------------------------------------------------------------

pub(super) fn is_retired(request: &Retirement, state: &Snapshot) -> bool {
    state
        .record(&(&request.machine).into())
        .is_some_and(|record| record.is_vacant() && record.latest.as_ref().is_some_and(|latest| latest.action == Action::Remove && matches!(latest.outcome, Some(Ok(_)))))
}

pub(super) fn owned(request: &Retirement, state: &Snapshot) -> Result<(Recorded, Timestamp), DeploymentError> {
    let Retirement { machine, capacity, provider_id, .. } = request;
    let (address, refused) = (Address::from(machine), || RemovalError::refused(UNMATCHED));
    let acquired = state.record(&address).and_then(|record| record.standing.as_ref()).ok_or_else(refused)?.at;
    let held = state.held(&address)?.filter(|held| held.owner.is_some() && held.identity.id == *provider_id).ok_or_else(refused)?;
    let is_here = state.output::<Value>(&address, SCOPE)? == Some(provider_scope(capacity)?);
    Ok(is_here.then_some((held, acquired)).ok_or_else(refused)?)
}
