use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::Recorded;
use zirbana_provisioning::graph::Action;

use super::report::ProviderImpact;
use super::{RemovalError, in_use, protected};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{deletes_boot_disk, is_ordered, provider};
use crate::machines::servers::{SCOPE, provider_scope, standing};
use crate::release::Running;
use crate::state::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(request: &Retirement, accounts: &Accounts, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
    let Retirement { machine, capacity, storage, .. } = request;
    state.protection(&machine.into()).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
    let (target, origin) = owned(request, state)?;
    let provider = provider(capacity).filter(|_| !is_ordered(capacity)).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let volumes = state.volumes.iter().filter(|(_, on)| *on == machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let account = accounts.compute(capacity, None).await?;
    let standing = standing(account.machines(), &target).await?;
    if let Some(instance) = &standing {
        (!serves(request, state, origin)? && !crate::ingress::occupied(state, machine)?).ok_or_else(in_use)?;
        match storage {
            StorageDisposition::Retain if deletes_boot_disk(capacity) => Err(RemovalError::refused("the provider deletes the root disk when retiring this machine")),
            StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
            _ => account.machines().owns(instance, target.owner).ok_or_else(unmatched),
        }?;
    }
    Ok(ProviderImpact { provider, id: target.identity.id, immutable_id: target.identity.immutable, storage: *storage, volumes, power: standing.map(|instance| instance.observed.power) })
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot) -> bool {
    let vacant = state.record(&(&request.machine).into()).filter(|record| record.is_vacant()).and_then(|record| record.latest.as_ref());
    vacant.is_some_and(|latest| latest.action == Action::Remove && matches!(latest.outcome, Some(Ok(_))))
}

fn serves(request: &Retirement, state: &Snapshot, origin: Timestamp) -> Result<bool, DeploymentError> {
    let releases = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(_), Segment::Release])).flat_map(|(_, record)| record.standing.iter().chain(record.open()));
    let running = releases.filter(|held| held.ended.unwrap_or(held.at) >= origin).filter_map(|held| Running::read(held).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(running.iter().any(|running| running.on(request.machine.name()).next().is_some()))
}

fn owned(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &Snapshot) -> Result<(Recorded, Timestamp), DeploymentError> {
    let address = Address::from(machine);
    let acquired = state.record(&address).and_then(|record| record.standing.as_ref()).ok_or_else(unmatched)?.at;
    let held = state.held(&address)?.filter(|held| held.owner.is_some() && held.identity.id == *provider_id).ok_or_else(unmatched)?;
    let is_here = state.output::<Value>(&address, SCOPE)? == Some(provider_scope(capacity)?);
    Ok(is_here.then_some((held, acquired)).ok_or_else(unmatched)?)
}

fn unmatched() -> RemovalError { RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location") }
