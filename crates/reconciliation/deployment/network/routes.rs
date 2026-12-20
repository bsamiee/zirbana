use core::cmp::Reverse;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::NetworkProvider;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::network::digitalocean::NatGateway;
use zirbana_vendors::network::{Attachment, Instance, Route, RouteTarget, SubnetRoutes};

use super::{Network, latest, receive, refuse, retained};
use crate::error::DeploymentError;

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(super) fn tracked(state: &EnvironmentState) -> impl Iterator<Item = (&Name, IpNet, IpNet)> {
    state
        .journal()
        .iter()
        .filter_map(|(id, operation)| match &id.target {
            OperationTarget::SubnetRoute { network, subnet, destination } => Some(((network, *subnet, *destination), id, operation)),
            _ => None,
        })
        .sorted_unstable_by_key(|(path, id, operation)| (*path, Reverse((id.revision.at, operation.at(), id.revision.id))))
        .dedup_by(|(left, _, _), (right, _, _)| left == right)
        .filter_map(|(path, id, operation)| (id.action != OperationAction::Retire || operation.outcome() != Some(&OperationOutcome::Applied)).then_some(path))
}

pub(crate) async fn reconcile_routes(
    environment: &Environment,
    accounts: &Accounts<'_>,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &environment.networks {
        let Some(NetworkProvider::Digitalocean { credential, .. }) = network.provider.as_ref() else { continue };
        let account = accounts.scope(credential.as_ref());
        let report = planned.get(&network.name).ok_or_else(|| refuse(&network.name, "the plan has no observations for this network"))?;
        let vpc = retained::<Instance>(state, &OperationTarget::VirtualNetwork(network.name.clone()))?;
        for subnet in &network.subnets {
            let removed = report.retirements.get(&subnet.cidr);
            if subnet.routes.is_empty() && removed.is_none() {
                continue;
            }
            let result = async {
                let native = retained::<Instance>(state, &OperationTarget::Subnet { network: network.name.clone(), subnet: subnet.cidr })?;
                let (vpc, native) = vpc.as_ref().zip(native.as_ref()).ok_or_else(|| refuse(&network.name, format!("{} has no native subnet identity", subnet.cidr)))?;
                let api = SubnetRoutes::digitalocean(&account, &vpc.id, &native.id)?;
                let observed = api.observe().await?;
                let proposed = report.routes.get(&subnet.cidr);
                for declared in &subnet.routes {
                    let IpNet::V4(destination) = declared.to else {
                        return Err(refuse(&network.name, format!("DigitalOcean's subnet routes cannot carry {}", declared.to)));
                    };
                    let previous = proposed.map(|routes| own(routes, destination, &network.name)).transpose()?.flatten();
                    let found = own(&observed, destination, &network.name)?;
                    match (report.subnets.get(&subnet.cidr), previous, found) {
                        (Some(None), _, _) | (_, None, None) => (),
                        (_, left, right) if left == right => (),
                        _ => return Err(refuse(&network.name, format!("route {destination} changed after planning"))),
                    }
                    let next = declared.via.name();
                    attachments
                        .get(next)
                        .filter(|bound| bound.vpc == vpc.id && bound.subnet == native.id)
                        .ok_or_else(|| refuse(next, format!("the next hop is outside {} subnet {}", network.name, subnet.cidr)))?;
                    let next_hop = droplet(state, next).ok_or_else(|| refuse(next, "the next hop has no native Droplet identity"))?;
                    let targets = BTreeSet::from([RouteTarget::Droplet(next_hop)]);
                    let target = OperationTarget::SubnetRoute { network: network.name.clone(), subnet: subnet.cidr, destination: declared.to };
                    reconcile(&api, (revision, target), destination, found, &targets, &network.name, state, lock).await?;
                }
                for &destination in removed.into_iter().flatten() {
                    let target = OperationTarget::SubnetRoute { network: network.name.clone(), subnet: subnet.cidr, destination };
                    let proposed = proposed.ok_or_else(|| refuse(&network.name, format!("{target} has no planned route observations")))?;
                    retire(&api, (revision, target), proposed, &observed, &network.name, state, lock).await?;
                }
                Ok::<_, DeploymentError>(())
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

pub(super) async fn reconcile(
    api: &SubnetRoutes<'_>,
    (revision, target): (Revision, OperationTarget),
    destination: Ipv4Net,
    found: Option<&Route>,
    desired: &BTreeSet<RouteTarget>,
    network: &Name,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let refuse = |reason: &str| refuse(network, format!("{target} {reason}"));
    let observed = found.map(|route| route.id.to_string());
    let owns = |operation: &Operation| matches!(operation.receipts().last(), Some(NativeReceipt::ProviderAllocation { identity, .. }) if observed.as_ref() == Some(identity));
    let repair = match (latest(state, &target), found) {
        (None, None) => OperationId { revision, target: target.clone(), action: OperationAction::Create },
        (Some((id, held)), None) if id.action == OperationAction::Retire && held.outcome() == Some(&OperationOutcome::Applied) =>
            OperationId { revision, target: target.clone(), action: OperationAction::Create },
        (Some((id, held)), _) if id.action == OperationAction::Retire && held.outcome().is_none() => return Err(refuse("has an unsettled retirement")),
        (Some((id, held)), Some(found)) if held.outcome().is_none() && id.revision == revision => {
            let interrupted = held.receipts().is_empty()
                && match id.action {
                    OperationAction::Create => found.target_urns == *desired,
                    OperationAction::Replace => state.journal().iter().any(|(id, operation)| id.target == target && operation.outcome() == Some(&OperationOutcome::Applied) && owns(operation)),
                    _ => false,
                };
            (owns(held) || interrupted).ok_or_else(|| refuse("could not be tied to the prior intent"))?;
            id.clone()
        }
        (Some((_, held)), Some(found)) if held.outcome() == Some(&OperationOutcome::Applied) && owns(held) => {
            if found.target_urns == *desired {
                return Ok(());
            }
            OperationId { revision, target: target.clone(), action: OperationAction::Replace }
        }
        (None, Some(_)) => return Err(refuse("is occupied by a route this deployment does not own")),
        (Some(_), None) => return Err(refuse("went missing after a recorded attempt")),
        (Some(_), Some(_)) => return Err(refuse("no longer matches the recorded route identity")),
    };
    lock.intend(state, &repair, Timestamp::now(), None).await?;
    let applied = match found {
        Some(found) if found.target_urns == *desired => found.clone(),
        Some(found) => {
            receive(state, lock, &repair, found.id.to_string(), found).await?;
            api.replace(found, desired).await?
        }
        None => api.create(destination, desired).await?,
    };
    (found.is_none_or(|found| found.id == applied.id) && applied.destination_cidr == destination && applied.target_urns == *desired)
        .ok_or_else(|| refuse("returned an unexpected identity, destination or next hop"))?;
    receive(state, lock, &repair, applied.id.to_string(), &applied).await?;
    lock.finish(state, &repair, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(())
}

pub(super) fn own<'route>(observed: &'route BTreeSet<Route>, destination: Ipv4Net, network: &Name) -> Result<Option<&'route Route>, DeploymentError> {
    observed
        .iter()
        .filter(|route| route.destination_cidr == destination && route.modifiable == Some(true))
        .at_most_one()
        .map_err(|_| refuse(network, format!("multiple writable routes claim {destination}")))
}

async fn retire(
    api: &SubnetRoutes<'_>,
    (revision, target): (Revision, OperationTarget),
    planned: &BTreeSet<Route>,
    observed: &BTreeSet<Route>,
    network: &Name,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let Some((prior, held)) = latest(state, &target) else { return Ok(()) };
    let id = match (prior.action, held.outcome()) {
        (OperationAction::Retire, None) => prior.clone(),
        (OperationAction::Retire, Some(OperationOutcome::Applied)) => return Ok(()),
        (_, Some(OperationOutcome::Applied)) => OperationId { revision, target, action: OperationAction::Retire },
        _ => return Err(refuse(network, format!("{target} has an earlier unsettled or rejected operation"))),
    };
    let basis = match owned_route(held, network)? {
        Some(route) => route,
        None if prior.action == OperationAction::Retire => state
            .journal()
            .iter()
            .filter(|(earlier, attempt)| earlier.target == id.target && earlier.action != OperationAction::Retire && attempt.outcome() == Some(&OperationOutcome::Applied))
            .max_by_key(|(id, op)| (id.revision.at, op.at(), id.revision.id))
            .map(|(_, attempt)| owned_route(attempt, network))
            .transpose()?
            .flatten()
            .ok_or_else(|| refuse(network, format!("{} has no recorded native route", id.target)))?,
        None => return Err(refuse(network, format!("{} has no recorded native route", id.target))),
    };
    let found = observed.iter().find(|route| route.id == basis.id);
    let before = planned.iter().find(|route| route.id == basis.id);
    (found == before && found.is_none_or(|route| route.modifiable == Some(true) && route.destination_cidr == basis.destination_cidr && route.target_urns == basis.target_urns))
        .ok_or_else(|| refuse(network, format!("{} changed since the plan or its recorded native receipt", id.target)))?;
    lock.intend(state, &id, Timestamp::now(), None).await?;
    receive(state, lock, &id, basis.id.to_string(), &basis).await?;
    if let Some(found) = found {
        api.retire(found).await?;
        api.observe().await?.iter().all(|route| route.id != basis.id).ok_or_else(|| refuse(network, format!("{} remains visible after removal", id.target)))?;
    }
    finish_retirement(state, lock, &id).await
}

fn owned_route(held: &Operation, network: &Name) -> Result<Option<Route>, DeploymentError> {
    let Some((identity, receipt)) = held.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderAllocation { identity, receipt } => Some((identity, receipt)),
        _ => None,
    }) else {
        return Ok(None);
    };
    let route: Route = serde_json::from_value(receipt.clone())?;
    (route.id.to_string() == *identity).then_some(Some(route)).ok_or_else(|| refuse(network, "the route receipt does not name the recorded native identity"))
}

async fn finish_retirement(state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>, id: &OperationId) -> Result<(), DeploymentError> {
    lock.complete(state, id, NativeReceipt::Removed, Timestamp::now()).await?;
    Ok(())
}

pub(super) async fn repair(
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    operation: &OperationId,
    name: &Name,
    prefix: IpNet,
    destination: IpNet,
) -> Result<bool, DeploymentError> {
    let IpNet::V4(destination) = destination else { return Ok(false) };
    let Some(network) = environment.networks.iter().find(|network| network.name == *name) else { return Ok(false) };
    let Some(NetworkProvider::Digitalocean { credential, .. }) = network.provider.as_ref() else { return Ok(false) };
    let Some(prior) = state.journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(saved) = owned_route(prior, name)? else { return Ok(false) };
    let Some(vpc) = retained::<Instance>(state, &OperationTarget::VirtualNetwork(name.clone()))? else { return Ok(false) };
    let Some(subnet) = retained::<Instance>(state, &OperationTarget::Subnet { network: name.clone(), subnet: prefix })? else { return Ok(false) };
    let account = accounts.scope(credential.as_ref());
    let api = SubnetRoutes::digitalocean(&account, &vpc.id, &subnet.id)?;
    let routes = api.observe().await?;
    if operation.action == OperationAction::Retire {
        if routes.iter().any(|route| route.id == saved.id) {
            return Ok(false);
        }
        finish_retirement(state, lock, operation).await?;
        return Ok(true);
    }
    let Some(declared) = network.subnets.iter().find(|subnet| subnet.cidr == prefix) else { return Ok(false) };
    let target = match declared.routes.iter().find(|route| route.to == IpNet::V4(destination)) {
        Some(route) => droplet(state, route.via.name()).map(RouteTarget::Droplet),
        None if destination == Ipv4Net::default() && declared.nat.is_some() =>
            retained::<NatGateway>(state, &OperationTarget::Nat { network: name.clone(), subnet: prefix })?.map(|gateway| RouteTarget::NatGateway(gateway.id)),
        None => None,
    };
    let Some(target) = target else { return Ok(false) };
    let Some(route) = own(&routes, destination, name)? else { return Ok(false) };
    match saved.id == route.id && route.target_urns == BTreeSet::from([target]) {
        false => Ok(false),
        true => {
            receive(state, lock, operation, route.id.to_string(), route).await?;
            lock.finish(state, operation, OperationOutcome::Applied, Timestamp::now()).await?;
            Ok(true)
        }
    }
}

fn droplet(state: &EnvironmentState, machine: &Name) -> Option<NonZero<u64>> { state.servers.get(machine)?.id.as_deref()?.parse().ok() }
