use std::collections::{BTreeMap, BTreeSet};
use jiff::Timestamp;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_machine::network::{forwarding_key, reconcile_sysctl, sysctl_matches};
use zirbana_ssh::connection::Connection;
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::network::Attachment;

use super::{latest, ownership, receive, refuse};
use crate::{DeploymentError, DriverError};

// --- [KERNEL] --------------------------------------------------------------------------

pub(super) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    connections: &BTreeMap<Name, Connection>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    for network in &environment.networks {
        let routes = network.subnets.iter().flat_map(|subnet| &subnet.routes);
        let forwarding = zirbana_document::error::grouped::<_, _, BTreeSet<_>>(routes.map(|route| (route.via.clone(), [forwarding_key(route.to)])));
        let owner = ownership(backend, environment, network);
        for (id, keys) in forwarding {
            let name = id.name();
            if attachments.get(name).is_none_or(|attachment| !attachment.forwarding) {
                continue;
            }
            let ssh = connections.get(name).ok_or_else(|| refuse(name, "the gateway cannot be reached to configure its guest kernel"))?;
            let settings = settings(&keys);
            let enabled = sysctl_matches(ssh, &settings).await.map_err(DriverError::from)?;
            let target = OperationTarget::GuestForwarding(id.clone());
            let recorded = latest(claim.state(), &target);
            let persisted = recorded.is_some_and(|(_, held)| held.outcome() == Some(&OperationOutcome::Applied));
            let prior = recorded.filter(|(_, held)| held.outcome().is_none()).map(|(attempt, _)| attempt.clone());
            match (prior, enabled) {
                (None, true) if persisted => continue,
                (prior, _) => {
                    let operation = prior.unwrap_or_else(|| OperationId { revision, target, action: OperationAction::Attach });
                    let identity = identity(claim.state(), name)?;
                    claim.intend(&operation, Timestamp::now(), Some(id)).await?;
                    receive(claim, &operation, identity.clone(), &(&keys, enabled)).await?;
                    reconcile_sysctl(ssh, &owner, &settings).await.map_err(DriverError::from)?;
                    claim.complete(&operation, receipt(identity, &keys)?, Timestamp::now()).await?;
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn repair(
    backend: &Name,
    environment: &Environment,
    ssh: &Connection,
    operation: &OperationId,
    claim: &mut Claim<'_>,
) -> Result<bool, DeploymentError> {
    let OperationTarget::GuestForwarding(machine) = &operation.target else { return Ok(false) };
    let Some(recorded) = claim.state().journal().get(operation).filter(|recorded| recorded.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity: native, receipt: saved }) = recorded.receipts().last() else { return Ok(false) };
    let name = machine.name();
    let identity = identity(claim.state(), name)?;
    let (families, _): (BTreeSet<String>, bool) = serde_path_to_error::deserialize(saved)?;
    let request = environment.networks.iter().find_map(|network| {
        let keys = network.subnets.iter().flat_map(|subnet| &subnet.routes).filter(|route| route.via == *machine).map(|route| forwarding_key(route.to)).collect::<BTreeSet<_>>();
        (!keys.is_empty() && keys.iter().copied().eq(families.iter().map(String::as_str))).then_some((network, keys))
    });
    let Some((network, keys)) = request.filter(|_| *native == identity) else { return Ok(false) };
    let owner = ownership(backend, environment, network);
    reconcile_sysctl(ssh, &owner, &settings(&keys)).await.map_err(DriverError::from)?;
    claim.complete(operation, receipt(identity, &keys)?, Timestamp::now()).await?;
    Ok(true)
}

fn identity(state: &Snapshot, name: &Name) -> Result<String, DeploymentError> {
    state.servers.get(name)
        .and_then(|allocation| allocation.immutable_id.as_ref().or(allocation.id.as_ref()))
        .cloned()
        .ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))
}

fn receipt(identity: String, keys: &BTreeSet<&str>) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity, receipt: serde_json::to_value((keys, true))? })
}

fn settings<'key>(keys: &BTreeSet<&'key str>) -> BTreeMap<&'key str, String> { keys.iter().map(|&key| (key, "1".to_owned())).collect() }
