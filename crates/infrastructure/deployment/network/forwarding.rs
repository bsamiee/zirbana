use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Id, Kind};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::routes::IpForwarding;

use super::{Topology, allocation, evidence, keep, owns, refuse, retained, routes, segment, settled};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GUESTS]

pub(super) async fn reconcile_guests(
    topology: &Topology<'_>,
    connections: &BTreeMap<Name, zirbana_ssh::Client>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    for network in topology.environment.networks.iter().filter(|network| network.provider.is_some()) {
        for (id, keys) in forwarded(network) {
            let name = id.name();
            if attachments.get(name).is_none_or(|attachment| !attachment.ip_forwarding) {
                continue;
            }
            let host = connections.get(name).cloned().map(Machine::from).ok_or_else(|| refuse(name, "the gateway cannot be reached to configure its guest kernel"))?;
            let identity = identity(claim.state(), name)?;
            let settings = settings(&keys);
            let is_enabled = sysctl::matches(&host, &settings).await?;
            let target = OperationTarget::GuestForwarding(id.clone());
            let prior = claim.state().journal().latest(&target).map(|(attempt, held)| (attempt.clone(), held.outcome().cloned(), held.clone()));
            let operation = match &prior {
                Some((attempt, None, held)) => {
                    (attempt.action == OperationAction::Attach && owns(held, &identity)).ok_or_else(|| refuse(name, "the gateway has a different unsettled forwarding operation"))?;
                    attempt.clone()
                }
                Some((_, Some(OperationOutcome::Applied), held)) if is_enabled && owns(held, &identity) && allocation::<BTreeSet<String>>(held)?.is_some_and(|held| is_same(&keys, &held)) => continue,
                _ => OperationId { revision, target, action: OperationAction::Attach },
            };
            claim.dispatch(&operation, Timestamp::now(), Some(id), evidence(&identity, &keys)?).await?;
            sysctl::reconcile(&host, &topology.owner(&network.name), &settings).await?;
            claim.complete(&operation, evidence(&identity, &keys)?, Timestamp::now()).await?;
        }
    }
    Ok(())
}

pub(super) async fn repair_guest(
    topology: &Topology<'_>,
    ssh: &zirbana_ssh::Client,
    claim: &mut Claim<'_, Deployed>,
    id: &OperationId,
    held: &Operation,
    machine: &Id<{ Kind::Machine }>,
) -> Result<bool, DeploymentError> {
    let identity = identity(claim.state(), machine.name())?;
    let recorded = allocation::<BTreeSet<String>>(held)?.filter(|_| id.action == OperationAction::Attach && owns(held, &identity));
    let networks = topology.environment.networks.iter().filter(|network| network.provider.is_some());
    let request = networks.filter_map(|network| Some((network, forwarded(network).remove(machine)?))).find(|(_, keys)| recorded.as_ref().is_some_and(|recorded| is_same(keys, recorded)));
    let Some((network, keys)) = request else { return Ok(false) };
    sysctl::reconcile(&Machine::from(ssh.clone()), &topology.owner(&network.name), &settings(&keys)).await?;
    claim.complete(id, evidence(&identity, &keys)?, Timestamp::now()).await?;
    Ok(true)
}

fn forwarded(network: &Vpc) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<&'static str>> {
    grouped(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| (route.via.clone(), [forwarding_key(route.to)])))
}

fn identity(state: &Snapshot<Deployed>, name: &Name) -> Result<String, DeploymentError> {
    state
        .contents
        .servers
        .get(name)
        .and_then(|allocation| allocation.immutable_id.as_ref().or(allocation.id.as_ref()))
        .cloned()
        .ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))
}

fn is_same(keys: &BTreeSet<&str>, recorded: &BTreeSet<String>) -> bool { keys.iter().copied().eq(recorded.iter().map(String::as_str)) }

fn settings<'key>(keys: &BTreeSet<&'key str>) -> BTreeMap<&'key str, String> { keys.iter().map(|&key| (key, "1".to_owned())).collect() }

// --- [INTERFACES]

pub(super) async fn reconcile_interfaces(
    topology: &Topology<'_>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    revision: Revision,
    enabled: bool,
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    let servers = claim.state().contents.servers.clone();
    for network in &topology.environment.networks {
        for (subnet, member) in network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |member| (subnet, member))) {
            let name = member.name();
            let Some(attachment) = attachments.get(name).filter(|attachment| attachment.ip_forwarding == enabled) else { continue };
            let reconciled = async {
                let target = OperationTarget::Gateway(member.clone());
                let pending = claim.state().journal().current(&target).filter(|(_, held)| held.outcome().is_none()).map(|(id, _)| id.clone());
                let recorded = retained::<IpForwarding>(claim.state(), &target)?;
                if !enabled && pending.is_none() && recorded.as_ref().is_none_or(|recorded| !recorded.enabled) {
                    return Ok(());
                }
                let Some(vpc) = topology.open(network).await? else { return Ok(()) };
                let (parent, gateway) = segment(claim.state(), &network.name, subnet.cidr)?;
                (attachment.network == parent.id && attachment.subnet == gateway.id).ok_or_else(|| refuse(name, "the gateway subnet changed after provisioning"))?;
                let interfaces = vpc.subnet(&parent, subnet).routes(&gateway);
                let machine = routes::machine(topology.environment, &servers, name)?;
                let Some(observed) = interfaces.ip_forwarding(machine).await? else { return Ok(()) };
                if pending.is_none() && observed.enabled == enabled {
                    return Ok(());
                }
                let action = if enabled { OperationAction::Attach } else { OperationAction::Detach };
                let id = pending.unwrap_or(OperationId { revision, target, action });
                (id.action == action).ok_or_else(|| refuse(name, format!("the gateway has an unsettled {} operation", id.action)))?;
                let created = servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
                    operation.action == OperationAction::Create && !matches!(claim.state().journal().get(operation).and_then(Operation::outcome), Some(OperationOutcome::Rejected { .. }))
                });
                created.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed interface"))?;
                recorded.is_none_or(|recorded| recorded.interface == observed.interface).ok_or_else(|| refuse(name, "the gateway interface differs from its native forwarding receipt"))?;
                claim.dispatch(&id, Timestamp::now(), Some(member.clone()), evidence(&observed.interface, &observed)?).await?;
                let applied = if observed.enabled == enabled { observed.clone() } else { interfaces.set_ip_forwarding(machine, &observed, enabled).await? };
                (applied.interface == observed.interface && applied.enabled == enabled).ok_or_else(|| refuse(name, "the interface did not reach its requested forwarding state"))?;
                Ok(claim.complete(&id, evidence(&applied.interface, &applied)?, Timestamp::now()).await?)
            }
            .await;
            keep(&mut failures, &network.name, reconciled)?;
        }
    }
    settled(failures)
}

pub(super) async fn repair_interface(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, held: &Operation, member: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let mut placed = topology.environment.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
    let Some((network, subnet)) = placed.find(|(network, subnet)| network.provider.is_some() && subnet.machines.contains(member)) else { return Ok(false) };
    let Some(vpc) = topology.open(network).await? else { return Ok(false) };
    let (parent, gateway) = segment(claim.state(), &network.name, subnet.cidr)?;
    let machine = routes::machine(topology.environment, &claim.state().contents.servers, member.name())?;
    let observed = vpc.subnet(&parent, subnet).routes(&gateway).ip_forwarding(machine).await?;
    let settled = observed.filter(|observed| observed.enabled == (id.action == OperationAction::Attach) && !held.receipts().is_empty() && owns(held, &observed.interface));
    let Some(forwarding) = settled else { return Ok(false) };
    claim.complete(id, evidence(&forwarding.interface, &forwarding)?, Timestamp::now()).await?;
    Ok(true)
}
