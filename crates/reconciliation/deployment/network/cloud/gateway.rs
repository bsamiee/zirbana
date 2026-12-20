use std::collections::BTreeMap;

use jiff::Timestamp;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::network::{Attachment, NetworkScope, SourceDestinationCheck};

use super::{allocated, machine};
use crate::error::DeploymentError;
use crate::network::{latest, ownership, receive, refuse, retained};

// --- [EC2] -----------------------------------------------------------------------------

pub(super) async fn ec2(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    configure: bool,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    for network in &environment.networks {
        let owner = ownership(backend, environment, network);
        let Some(vpc) = NetworkScope::new(accounts, network, &owner).filter(|vpc| vpc.provider() == Provider::Aws) else { continue };
        for (subnet, member) in network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |member| (subnet, member))) {
            let name = member.name();
            let target = OperationTarget::Gateway(member.clone());
            let Some(attachment) = attachments.get(name).filter(|attachment| attachment.forwarding == configure) else { continue };
            let previous = retained::<SourceDestinationCheck>(state, &target)?;
            let pending = latest(state, &target).filter(|(_, held)| held.outcome().is_none()).map(|(operation, _)| operation.clone());
            if !configure && previous.as_ref().is_none_or(|previous| previous.enabled) && pending.is_none() {
                continue;
            }
            let (parent, gateway) = allocated(state, &network.name, subnet.cidr)?;
            let segment = vpc.subnet(&parent, subnet);
            let driver = segment.cloud_routes(&gateway).ok_or_else(|| refuse(name, "the EC2 gateway subnet is unavailable"))?;
            (attachment.vpc == parent.id && attachment.subnet == gateway.id).ok_or_else(|| refuse(name, "the gateway subnet changed after provisioning"))?;
            let Some(current) = driver.source_destination_check(machine(environment, state, name)?, None).await? else { continue };
            let desired = !configure;
            let managed =
                state.servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
                    operation.action == OperationAction::Create && state.journal().get(operation).and_then(zirbana_state::journal::Operation::outcome) == Some(&OperationOutcome::Applied)
                });
            match (pending, current.enabled == desired) {
                (None, true) => continue,
                (pending, _) => {
                    managed.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed EC2 interface"))?;
                    previous.as_ref().is_none_or(|previous| previous.interface == current.interface).ok_or_else(|| refuse(name, "the gateway interface differs from its native forwarding receipt"))?;
                    let action = if configure { OperationAction::Attach } else { OperationAction::Detach };
                    let operation = pending.filter(|operation| operation.action == action).unwrap_or(OperationId { revision, target, action });
                    lock.intend(state, &operation, Timestamp::now(), Some(member.clone())).await?;
                    receive(state, lock, &operation, current.interface.clone(), &current).await?;
                    let applied = match current.enabled == desired {
                        true => current,
                        false => driver.source_destination_check(machine(environment, state, name)?, Some((&current, desired))).await?.ok_or_else(|| refuse(name, "the EC2 interface became unavailable"))?,
                    };
                    receive(state, lock, &operation, applied.interface.clone(), &applied).await?;
                    (applied.enabled == desired).ok_or_else(|| refuse(name, "the EC2 source-destination check did not reach its requested state"))?;
                    lock.finish(state, &operation, OperationOutcome::Applied, Timestamp::now()).await?;
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    operation: &OperationId,
    name: &Name,
) -> Result<bool, DeploymentError> {
    use zirbana_state::journal::NativeReceipt;

    let Some(held) = state.journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity, .. }) = held.receipts().last() else { return Ok(false) };
    let Some((network, subnet)) =
        environment.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet))).find(|(_, subnet)| subnet.machines.iter().any(|member| member.name() == name))
    else {
        return Ok(false);
    };
    let owner = ownership(backend, environment, network);
    let Some(vpc) = NetworkScope::new(accounts, network, &owner) else { return Ok(false) };
    let (parent, gateway) = allocated(state, &network.name, subnet.cidr)?;
    let segment = vpc.subnet(&parent, subnet);
    let Some(api) = segment.cloud_routes(&gateway) else { return Ok(false) };
    let desired = match operation.action {
        OperationAction::Attach => false,
        OperationAction::Detach => true,
        _ => return Ok(false),
    };
    let current = api.source_destination_check(machine(environment, state, name)?, None).await?;
    let Some(current) = current.filter(|current| current.enabled == desired && &current.interface == identity) else { return Ok(false) };
    receive(state, lock, operation, current.interface.clone(), &current).await?;
    lock.finish(state, operation, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(true)
}
