use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;

use super::{latest, ownership, refuse};
use crate::DeploymentError;

// --- [KERNEL] --------------------------------------------------------------------------

pub(super) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    connections: &BTreeMap<Name, zirbana_ssh::Client>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    for network in environment.networks.iter().filter(|network| network.provider.is_some()) {
        let routes = network.subnets.iter().flat_map(|subnet| &subnet.routes);
        let forwarding = zirbana::errors::grouped::<_, _, BTreeSet<_>>(routes.map(|route| (route.via.clone(), [forwarding_key(route.to)])));
        let owner = ownership(backend, environment, network);
        for (id, keys) in forwarding {
            let name = id.name();
            if attachments.get(name).is_none_or(|attachment| !attachment.ip_forwarding) {
                continue;
            }
            let host = connections.get(name).cloned().map(Machine::from).ok_or_else(|| refuse(name, "the gateway cannot be reached to configure its guest kernel"))?;
            let identity = identity(claim.state(), name)?;
            let settings = settings(&keys);
            let enabled = sysctl::matches(&host, &settings).await?;
            let target = OperationTarget::GuestForwarding(id.clone());
            let (prior, persisted) = match latest(claim.state(), &target) {
                Some((attempt, held)) if held.outcome().is_none() => {
                    (attempt.action == OperationAction::Attach).ok_or_else(|| refuse(name, "the gateway has a different unsettled forwarding operation"))?;
                    receipt_state(held)?.is_none_or(|(native, _, _)| native == identity).ok_or_else(|| refuse(name, "the gateway no longer matches its recorded native identity"))?;
                    (Some(attempt.clone()), false)
                }
                Some((_, held)) if held.outcome() == Some(&OperationOutcome::Applied) =>
                    (None, receipt_state(held)?.is_some_and(|(native, families, applied)| applied && native == identity && same_keys(&keys, &families))),
                _ => (None, false),
            };
            if prior.is_some() || !enabled || !persisted {
                let operation = prior.unwrap_or(OperationId { revision, target, action: OperationAction::Attach });
                claim.dispatch(&operation, Timestamp::now(), Some(id), receipt(identity.clone(), &keys, enabled)?).await?;
                sysctl::reconcile(&host, &owner, &settings).await?;
                claim.complete(&operation, receipt(identity, &keys, true)?, Timestamp::now()).await?;
            }
        }
    }
    Ok(())
}

pub(super) async fn repair(backend: &Name, environment: &Environment, ssh: &zirbana_ssh::Client, operation: &OperationId, claim: &mut Claim<'_>) -> Result<bool, DeploymentError> {
    let OperationTarget::GuestForwarding(machine) = &operation.target else { return Ok(false) };
    if operation.action != OperationAction::Attach {
        return Ok(false);
    }
    let Some(recorded) = claim.state().journal().get(operation).filter(|recorded| recorded.outcome().is_none()) else { return Ok(false) };
    let Some((native, families, _)) = receipt_state(recorded)? else { return Ok(false) };
    let name = machine.name();
    let identity = identity(claim.state(), name)?;
    let request = environment.networks.iter().filter(|network| network.provider.is_some() && network.subnets.iter().any(|subnet| subnet.machines.contains(machine))).find_map(|network| {
        let keys = network.subnets.iter().flat_map(|subnet| &subnet.routes).filter(|route| route.via == *machine).map(|route| forwarding_key(route.to)).collect::<BTreeSet<_>>();
        (!keys.is_empty() && same_keys(&keys, &families)).then_some((network, keys))
    });
    let Some((network, keys)) = request.filter(|_| native == identity) else { return Ok(false) };
    let owner = ownership(backend, environment, network);
    sysctl::reconcile(&Machine::from(ssh.clone()), &owner, &settings(&keys)).await?;
    claim.complete(operation, receipt(identity, &keys, true)?, Timestamp::now()).await?;
    Ok(true)
}

fn identity(state: &Snapshot, name: &Name) -> Result<String, DeploymentError> {
    state.servers.get(name).and_then(|allocation| allocation.immutable_id.as_ref().or(allocation.id.as_ref())).cloned().ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))
}

fn receipt(identity: String, keys: &BTreeSet<&str>, enabled: bool) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity, receipt: serde_json::to_value((keys, enabled))? })
}

fn receipt_state(held: &Operation) -> Result<Option<(&str, BTreeSet<String>, bool)>, DeploymentError> {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity, receipt }) => {
            let (families, applied) = serde_path_to_error::deserialize(receipt)?;
            Ok(Some((identity.as_str(), families, applied)))
        }
        _ => Ok(None),
    }
}

fn same_keys(keys: &BTreeSet<&str>, families: &BTreeSet<String>) -> bool { keys.iter().copied().eq(families.iter().map(String::as_str)) }

fn settings<'key>(keys: &BTreeSet<&'key str>) -> BTreeMap<&'key str, String> { keys.iter().map(|&key| (key, "1".to_owned())).collect() }
