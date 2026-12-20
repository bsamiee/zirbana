use core::cmp::Reverse;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::vpc::NetworkProvider;
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::network::digitalocean::NatGateway;
use zirbana_vendors::network::{Attachment, Instance, Route, RouteTarget, SubnetRoutes};

use super::{Network, latest, refuse, retained};
use crate::DeploymentError;

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(super) fn tracked(state: &Snapshot) -> impl Iterator<Item = (&Name, IpNet, IpNet)> {
    state
        .journal()
        .iter()
        .filter_map(|(id, operation)| match &id.target {
            OperationTarget::SubnetRoute { network, subnet, destination } => Some(((network, *subnet, *destination), id, operation)),
            _ => None,
        })
        .sorted_unstable_by_key(|(path, id, operation)| (*path, Reverse((operation.at(), id.revision))))
        .dedup_by(|(left, _, _), (right, _, _)| left == right)
        .filter_map(|(path, id, operation)| (id.action != OperationAction::Retire || operation.outcome() != Some(&OperationOutcome::Applied)).then_some(path))
}

pub(crate) async fn reconcile_routes(
    environment: &Environment,
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &environment.networks {
        let Some(NetworkProvider::Digitalocean { credential, .. }) = network.provider.as_ref() else { continue };
        let account = accounts.scope(credential.as_ref());
        let network_result = async {
            let report = planned.get(&network.name).ok_or_else(|| refuse(&network.name, "the plan has no observations for this network"))?;
            let vpc = retained::<Instance>(claim.state(), &OperationTarget::VirtualNetwork(network.name.clone()))?
                .filter(|instance| instance.ready)
                .ok_or_else(|| refuse(&network.name, "no ready VPC receipt was recorded"))?;
            for subnet in &network.subnets {
                let removed = report.retirements.get(&subnet.cidr).filter(|destinations| !destinations.is_empty());
                if subnet.routes.is_empty() && removed.is_none() {
                    continue;
                }
                let result = async {
                    let native = retained::<Instance>(claim.state(), &OperationTarget::Subnet { network: network.name.clone(), subnet: subnet.cidr })?
                        .filter(|instance| instance.ready)
                        .ok_or_else(|| refuse(&network.name, format!("{} has no ready native subnet identity", subnet.cidr)))?;
                    let planned_subnet = report.subnets.get(&subnet.cidr);
                    (!matches!(planned_subnet, Some(Some(prior)) if prior.id != native.id))
                        .ok_or_else(|| refuse(&network.name, format!("subnet {} changed after planning", subnet.cidr)))?;
                    let api = SubnetRoutes::digitalocean(&account, &vpc.id, &native.id)?;
                    let observed = api.observe().await?;
                    let proposed = report.routes.get(&subnet.cidr);
                    for declared in &subnet.routes {
                        let route_result = async {
                            let IpNet::V4(destination) = declared.to else {
                                return Err(refuse(&network.name, format!("DigitalOcean's subnet routes cannot carry {}", declared.to)));
                            };
                            let found = own(&observed, destination, &network.name)?;
                            let unchanged = match (planned_subnet, proposed) {
                                (Some(None), None) => true,
                                (Some(Some(_)), Some(routes)) => own(routes, destination, &network.name)? == found,
                                (Some(Some(prior)), None) => !prior.ready && found.is_none(),
                                _ => false,
                            };
                            unchanged.ok_or_else(|| refuse(&network.name, format!("route {destination} changed after planning")))?;
                            let next = declared.via.name();
                            attachments
                                .get(next)
                                .filter(|bound| bound.vpc == vpc.id && bound.subnet == native.id)
                                .ok_or_else(|| refuse(next, format!("the next hop is outside {} subnet {}", network.name, subnet.cidr)))?;
                            let next_hop = droplet(claim.state(), next).ok_or_else(|| refuse(next, "the next hop has no native Droplet identity"))?;
                            let targets = BTreeSet::from([RouteTarget::Droplet(next_hop)]);
                            let target = OperationTarget::SubnetRoute { network: network.name.clone(), subnet: subnet.cidr, destination: declared.to };
                            reconcile(&api, (revision, target), destination, found, &targets, &network.name, claim).await
                        }
                        .await;
                        push_failure(&mut failures, &network.name, route_result)?;
                    }
                    for &destination in removed.into_iter().flatten() {
                        let route_result = async {
                            let target = OperationTarget::SubnetRoute { network: network.name.clone(), subnet: subnet.cidr, destination };
                            let proposed = proposed.ok_or_else(|| refuse(&network.name, format!("{target} has no planned route observations")))?;
                            retire(&api, (revision, target), destination, proposed, &observed, &network.name, claim).await
                        }
                        .await;
                        push_failure(&mut failures, &network.name, route_result)?;
                    }
                    Ok::<_, DeploymentError>(())
                }
                .await;
                push_failure(&mut failures, &network.name, result)?;
            }
            Ok::<_, DeploymentError>(())
        }
        .await;
        push_failure(&mut failures, &network.name, network_result)?;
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
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let refuse = |reason: &str| refuse(network, format!("{target} {reason}"));
    let observed = found.map(|route| route.id.to_string());
    let owns = |operation: &Operation| matches!(operation.receipts().last(), Some(NativeReceipt::ProviderAllocation { identity, .. }) if observed.as_ref() == Some(identity));
    let repair = match (latest(claim.state(), &target), found) {
        (None, None) => OperationId { revision, target: target.clone(), action: OperationAction::Create },
        (Some((id, held)), None) if id.action == OperationAction::Retire && held.outcome() == Some(&OperationOutcome::Applied) =>
            OperationId { revision, target: target.clone(), action: OperationAction::Create },
        (Some((id, held)), _) if id.action == OperationAction::Retire && held.outcome().is_none() => return Err(refuse("has an unsettled retirement")),
        (Some((id, held)), Some(found)) if held.outcome().is_none() && id.revision == revision => {
            let interrupted = held.receipts().is_empty()
                && match id.action {
                    OperationAction::Create => found.target_urns == *desired,
                    OperationAction::Replace => claim
                        .state()
                        .journal()
                        .latest_where(&target, |_, operation| operation.outcome() == Some(&OperationOutcome::Applied))
                        .is_some_and(|(entry, operation)| entry.action != OperationAction::Retire && owns(operation)),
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
    let applied = match found {
        Some(found) if found.target_urns == *desired => found.clone(),
        Some(found) => {
            claim.dispatch(&repair, Timestamp::now(), None, allocation(found)?).await?;
            api.replace(found, desired).await?
        }
        None => {
            claim.intend(&repair, Timestamp::now(), None).await?;
            api.create(destination, desired).await?
        }
    };
    (found.is_none_or(|found| found.id == applied.id) && applied.destination_cidr == destination && applied.target_urns == *desired)
        .ok_or_else(|| refuse("returned an unexpected identity, destination or next hop"))?;
    claim.complete(&repair, allocation(&applied)?, Timestamp::now()).await?;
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
    destination: IpNet,
    planned: &BTreeSet<Route>,
    observed: &BTreeSet<Route>,
    network: &Name,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let Some((prior, held)) = latest(claim.state(), &target) else { return Ok(()) };
    let id = match (prior.action, held.outcome()) {
        (OperationAction::Retire, None) => prior.clone(),
        (OperationAction::Retire, Some(OperationOutcome::Applied)) => return Ok(()),
        (_, Some(OperationOutcome::Applied)) => OperationId { revision, target, action: OperationAction::Retire },
        _ => return Err(refuse(network, format!("{target} has an earlier unsettled or rejected operation"))),
    };
    let basis = basis_route(claim.state(), &id.target, prior.action, held, network)?
        .ok_or_else(|| refuse(network, format!("{} has no recorded native route", id.target)))?;
    (IpNet::V4(basis.destination_cidr) == destination)
        .ok_or_else(|| refuse(network, format!("{} recorded a receipt for {}", id.target, basis.destination_cidr)))?;
    let found = observed.iter().find(|route| route.id == basis.id);
    let before = planned.iter().find(|route| route.id == basis.id);
    (found == before && found.is_none_or(|route| route.modifiable == Some(true) && route.destination_cidr == basis.destination_cidr && route.target_urns == basis.target_urns))
        .ok_or_else(|| refuse(network, format!("{} changed since the plan or its recorded native receipt", id.target)))?;
    claim.dispatch(&id, Timestamp::now(), None, allocation(&basis)?).await?;
    if let Some(found) = found {
        api.retire(found).await?;
        api.observe().await?.iter().all(|route| route.id != basis.id).ok_or_else(|| refuse(network, format!("{} remains visible after removal", id.target)))?;
    }
    claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?;
    Ok(())
}

fn basis_route(state: &Snapshot, target: &OperationTarget, action: OperationAction, held: &Operation, network: &Name) -> Result<Option<Route>, DeploymentError> {
    match owned_route(held, network)? {
        Some(route) => Ok(Some(route)),
        None if held.outcome().is_none() && matches!(action, OperationAction::Retire | OperationAction::Replace) => state
            .journal()
            .latest_where(target, |earlier, attempt| earlier.action != OperationAction::Retire && attempt.outcome() == Some(&OperationOutcome::Applied))
            .map(|(_, attempt)| owned_route(attempt, network))
            .transpose()
            .map(Option::flatten),
        None => Ok(None),
    }
}

fn owned_route(held: &Operation, network: &Name) -> Result<Option<Route>, DeploymentError> {
    let Some((identity, receipt)) = held.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderAllocation { identity, receipt } => Some((identity, receipt)),
        _ => None,
    }) else {
        return Ok(None);
    };
    let route: Route = serde_path_to_error::deserialize(receipt)?;
    (route.id.to_string() == *identity).then_some(Some(route)).ok_or_else(|| refuse(network, "the route receipt does not name the recorded native identity"))
}

fn allocation(route: &Route) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity: route.id.to_string(), receipt: serde_json::to_value(route)? })
}

fn push_failure(failures: &mut Vec<(Name, DeploymentError)>, network: &Name, result: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    match result {
        Ok(()) => Ok(()),
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => {
            failures.push((network.clone(), error));
            Ok(())
        }
    }
}

pub(super) async fn repair(
    environment: &Environment,
    accounts: &Accounts,
    claim: &mut Claim<'_>,
    operation: &OperationId,
    name: &Name,
    prefix: IpNet,
    destination: IpNet,
) -> Result<bool, DeploymentError> {
    let IpNet::V4(destination) = destination else { return Ok(false) };
    let Some(network) = environment.networks.iter().find(|network| network.name == *name) else { return Ok(false) };
    let Some(NetworkProvider::Digitalocean { credential, .. }) = network.provider.as_ref() else { return Ok(false) };
    let Some(prior) = claim.state().journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(saved) = basis_route(claim.state(), &operation.target, operation.action, prior, name)? else { return Ok(false) };
    (saved.destination_cidr == destination).ok_or_else(|| refuse(name, format!("{} recorded a receipt for {}", operation.target, saved.destination_cidr)))?;
    let Some(vpc) = retained::<Instance>(claim.state(), &OperationTarget::VirtualNetwork(name.clone()))?.filter(|instance| instance.ready) else { return Ok(false) };
    let Some(subnet) = retained::<Instance>(claim.state(), &OperationTarget::Subnet { network: name.clone(), subnet: prefix })?.filter(|instance| instance.ready) else { return Ok(false) };
    let account = accounts.scope(credential.as_ref());
    let api = SubnetRoutes::digitalocean(&account, &vpc.id, &subnet.id)?;
    let routes = api.observe().await?;
    if operation.action == OperationAction::Retire {
        if routes.iter().any(|route| route.id == saved.id) {
            return Ok(false);
        }
        claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await?;
        return Ok(true);
    }
    let Some(declared) = network.subnets.iter().find(|candidate| candidate.cidr == prefix) else { return Ok(false) };
    let target = match declared.routes.iter().find(|route| route.to == IpNet::V4(destination)) {
        Some(route) => droplet(claim.state(), route.via.name()).map(RouteTarget::Droplet),
        None if destination == Ipv4Net::default() && declared.nat.is_some() =>
            retained::<NatGateway>(claim.state(), &OperationTarget::Nat { network: name.clone(), subnet: prefix })?.filter(NatGateway::active).map(|gateway| RouteTarget::NatGateway(gateway.id)),
        None => None,
    };
    let Some(target) = target else { return Ok(false) };
    let Some(route) = own(&routes, destination, name)? else { return Ok(false) };
    if saved.id == route.id && route.target_urns == BTreeSet::from([target]) {
        claim.complete(operation, allocation(route)?, Timestamp::now()).await?;
        Ok(true)
    } else { Ok(false) }
}

fn droplet(state: &Snapshot, machine: &Name) -> Option<NonZero<u64>> { state.servers.get(machine)?.id.as_deref()?.parse().ok() }
