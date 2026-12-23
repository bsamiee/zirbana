use std::collections::BTreeMap;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::vpc::NetworkProvider;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::network::{Attachment, Scope, SourceDestinationCheck};

use super::{allocated, machine};
use crate::DeploymentError;
use crate::network::{latest, ownership, refuse};

// --- [EC2] -----------------------------------------------------------------------------

pub(super) async fn ec2(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    configure: bool,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &environment.networks {
        let owner = ownership(backend, environment, network);
        let Some(vpc) = Scope::new(accounts, network, &owner).filter(|vpc| vpc.provider() == Provider::Aws) else { continue };
        for (subnet, member) in network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |member| (subnet, member))) {
            let name = member.name();
            let Some(attachment) = attachments.get(name).filter(|attachment| attachment.forwarding == configure) else { continue };
            let result = async {
                let target = OperationTarget::Gateway(member.clone());
                let previous = latest_allocation(claim.state(), &target)?;
                let pending = latest(claim.state(), &target).filter(|(_, held)| held.outcome().is_none()).map(|(operation, held)| (operation.clone(), held.receipts().last().cloned()));
                if !configure && previous.as_ref().is_none_or(|previous| previous.enabled) && pending.is_none() {
                    return Ok(());
                }
                let (parent, gateway) = allocated(claim.state(), &network.name, subnet.cidr)?;
                let segment = vpc.subnet(&parent, subnet);
                let driver = segment.cloud_routes(&gateway).ok_or_else(|| refuse(name, "the EC2 gateway subnet is unavailable"))?;
                (attachment.vpc == parent.id && attachment.subnet == gateway.id).ok_or_else(|| refuse(name, "the gateway subnet changed after provisioning"))?;
                let Some(current) = driver.source_destination_check(machine(environment, claim.state(), name)?, None).await? else { return Ok(()) };
                let desired = !configure;
                let managed =
                    claim.state().servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
                        operation.action == OperationAction::Create && claim.state().journal().get(operation).and_then(Operation::outcome) == Some(&OperationOutcome::Applied)
                    });
                match (pending, current.enabled == desired) {
                    (None, true) => (),
                    (pending, unchanged) => {
                        let action = if configure { OperationAction::Attach } else { OperationAction::Detach };
                        if let Some((existing, _)) = pending.as_ref().filter(|(existing, _)| existing.action != action) {
                            return Err(refuse(name, format!("the gateway has an unsettled {} operation", existing.action)));
                        }
                        managed.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed EC2 interface"))?;
                        previous
                            .as_ref()
                            .is_none_or(|previous| previous.interface == current.interface)
                            .ok_or_else(|| refuse(name, "the gateway interface differs from its native forwarding receipt"))?;
                        let (operation, last) = match pending {
                            Some(pending) => pending,
                            None => {
                                let operation = OperationId { revision, target, action };
                                claim.intend(&operation, Timestamp::now(), Some(member.clone())).await?;
                                (operation, None)
                            }
                        };
                        let applied = if unchanged {
                            current
                        } else {
                            let before = evidence(&current)?;
                            if last.as_ref() != Some(&before) {
                                claim.receive(&operation, before).await?;
                            }
                            let updated = driver
                                .source_destination_check(machine(environment, claim.state(), name)?, Some((&current, desired)))
                                .await?
                                .ok_or_else(|| refuse(name, "the EC2 interface became unavailable"))?;
                            (updated.interface == current.interface).ok_or_else(|| refuse(name, "the gateway interface changed during reconciliation"))?;
                            updated
                        };
                        (applied.enabled == desired).ok_or_else(|| refuse(name, "the EC2 source-destination check did not reach its requested state"))?;
                        claim.complete(&operation, evidence(&applied)?, Timestamp::now()).await?;
                    }
                }
                Ok(())
            }
            .await;
            match result {
                Ok(()) => (),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => failures.push((network.name.clone(), error)),
            }
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))
}

pub(super) async fn repair(backend: &Name, environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, operation: &OperationId, name: &Name) -> Result<bool, DeploymentError> {
    let desired = match operation.action {
        OperationAction::Attach => false,
        OperationAction::Detach => true,
        _ => return Ok(false),
    };
    let Some(held) = claim.state().journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity, .. }) = held.receipts().last() else { return Ok(false) };
    let Some((network, subnet)) = environment
        .networks
        .iter()
        .filter(|network| matches!(network.provider, Some(NetworkProvider::Aws { .. })))
        .flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)))
        .find(|(_, subnet)| subnet.machines.iter().any(|member| member.name() == name))
    else {
        return Ok(false);
    };
    let owner = ownership(backend, environment, network);
    let Some(vpc) = Scope::new(accounts, network, &owner) else { return Ok(false) };
    let (parent, gateway) = allocated(claim.state(), &network.name, subnet.cidr)?;
    let segment = vpc.subnet(&parent, subnet);
    let Some(api) = segment.cloud_routes(&gateway) else { return Ok(false) };
    let current = api.source_destination_check(machine(environment, claim.state(), name)?, None).await?;
    let Some(current) = current.filter(|current| current.enabled == desired && &current.interface == identity) else { return Ok(false) };
    claim.complete(operation, evidence(&current)?, Timestamp::now()).await?;
    Ok(true)
}

fn latest_allocation(state: &Snapshot, target: &OperationTarget) -> Result<Option<SourceDestinationCheck>, DeploymentError> {
    state
        .journal()
        .latest_where(target, |_, held| held.receipts().iter().any(|receipt| matches!(receipt, NativeReceipt::ProviderAllocation { .. })))
        .and_then(|(_, held)| {
            held.receipts().iter().rev().find_map(|receipt| match receipt {
                NativeReceipt::ProviderAllocation { receipt, .. } => Some(receipt),
                _ => None,
            })
        })
        .map(serde_path_to_error::deserialize)
        .transpose()
        .map_err(DeploymentError::from)
}

fn evidence(state: &SourceDestinationCheck) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity: state.interface.clone(), receipt: serde_json::to_value(state)? })
}
