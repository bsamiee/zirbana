use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::{Nat, NetworkProvider, Subnet, VirtualNetwork};
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::network::digitalocean::{Account, NatGateway, NatPlacement, NatRequest, Peering};
use zirbana_vendors::network::{Instance, RouteTarget, SubnetRoutes};

use super::{Network, Resource, label, receive, refuse, retained, routes};
use crate::error::DeploymentError;

// --- [OBSERVATIONS] --------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Policies {
    pub peerings: BTreeMap<Name, Option<Peering>>,
    pub nat: BTreeMap<IpNet, Option<NatGateway>>,
}

impl Policies {
    pub(super) fn empty(&self) -> bool { self.peerings.is_empty() && self.nat.is_empty() }
}

pub(super) async fn observe(backend: &Name, environment: &Environment, network: &VirtualNetwork, accounts: &Accounts<'_>) -> Result<Policies, DeploymentError> {
    let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &network.provider else {
        (network.peers.is_empty() && network.subnets.iter().all(|subnet| subnet.nat.is_none())).ok_or_else(|| refuse(&network.name, "the declared provider has no peering or NAT deployment path"))?;
        return Ok(Policies::default());
    };
    let gateways = network.subnets.iter().filter_map(|subnet| subnet.nat.as_ref().map(|nat| (subnet.cidr, nat)));
    let api = match network.peers.is_empty() && gateways.clone().next().is_none() {
        true => return Ok(Policies::default()),
        false => Account::connect(&accounts.scope(credential.as_ref()), network.name.as_ref())?,
    };
    let (peers, nat) = futures::try_join!(
        async {
            match network.peers.is_empty() {
                true => Ok(Vec::new()),
                false => api.peerings().await,
            }
        },
        async {
            match gateways.clone().any(|(_, desired)| desired.existing.is_none()) {
                true => api.nat_gateways().await,
                false => Ok(Vec::new()),
            }
        },
    )?;
    let peerings = network
        .peers
        .iter()
        .map(|peer| {
            let name = edge_label(backend, environment, &network.name, peer)?;
            let found = peers.iter().filter(|observed| observed.name == name.as_ref()).at_most_one().map_err(|_| refuse(peer, "the provider returned multiple peerings for the declared identity"))?;
            Ok((peer.clone(), found.cloned()))
        })
        .collect::<Result<_, DeploymentError>>()?;
    let nat = stream::iter(gateways)
        .then(async |(cidr, desired)| {
            let found = match desired.existing.as_deref() {
                Some(id) => api.nat(uuid(&network.name, id)?).await?,
                None => {
                    let name = gateway_label(backend, environment, &network.name, cidr)?;
                    nat.iter()
                        .filter(|gateway| gateway.name == name.as_ref() && gateway.region == *region)
                        .at_most_one()
                        .map_err(|_| refuse(&network.name, format!("{cidr} matches multiple native NAT gateways")))?
                        .cloned()
                }
            };
            Ok::<_, DeploymentError>((cidr, found))
        })
        .try_collect()
        .await?;
    Ok(Policies { peerings, nat })
}

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(super) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    planned: &BTreeMap<Name, Network>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &environment.networks {
        let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &network.provider else { continue };
        let report = planned.get(&network.name).ok_or_else(|| refuse(&network.name, "no network policy observations were recorded"))?;
        if report.policies.empty() {
            continue;
        }
        let scope = accounts.scope(credential.as_ref());
        let api = Account::connect(&scope, network.name.as_ref())?;
        let parent = vpc(state, &network.name)?;
        for peer in &network.peers {
            let applied = async {
                let remote = vpc(state, peer)?;
                let name = edge_label(backend, environment, &network.name, peer)?;
                let members = [uuid(&network.name, &parent.id)?, uuid(peer, &remote.id)?];
                let declared = report.policies.peerings.get(peer).cloned().flatten();
                let edge = if network.name <= *peer {
                    OperationTarget::Peering { network: network.name.clone(), peer: peer.clone() }
                } else {
                    OperationTarget::Peering { network: peer.clone(), peer: network.name.clone() }
                };
                let operation = Resource { network: &network.name, revision, target: edge };
                peering(&api, operation, &name, members, declared, state, lock).await
            }
            .await;
            keep(&mut failures, &network.name, applied)?;
        }
        for subnet in &network.subnets {
            let Some(desired) = &subnet.nat else { continue };
            let applied = async {
                let request = Gateway { name: gateway_label(backend, environment, &network.name, subnet.cidr)?, network: &network.name, region, subnet, desired };
                let operation = Resource { network: &network.name, revision, target: OperationTarget::Nat { network: network.name.clone(), subnet: subnet.cidr } };
                let current = report.policies.nat.get(&subnet.cidr).cloned().flatten();
                let created = request.reconcile(&api, operation, &parent, current, state, lock).await?;
                request.route(&scope, revision, &parent, report, &created, state, lock).await
            }
            .await;
            keep(&mut failures, &network.name, applied)?;
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))
}

async fn peering(
    api: &Account<'_>,
    operation: Resource<'_>,
    label: &Name,
    members: [Uuid; 2],
    observed: Option<Peering>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let (id, peer) = operation.acquire(observed, false, false, |peer| peer.id.to_string(), async |_| api.create_peering(label, members).await, state, lock).await?;
    operation.settle(&id, peer.id.to_string(), &peer, peer.connects(members), state, lock).await
}

struct Gateway<'desired> {
    name: Name,
    network: &'desired Name,
    region: &'desired str,
    subnet: &'desired Subnet,
    desired: &'desired Nat,
}

impl Gateway<'_> {
    async fn reconcile(
        &self,
        api: &Account<'_>,
        operation: Resource<'_>,
        parent: &Instance,
        current: Option<NatGateway>,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<NatGateway, DeploymentError> {
        let name = current.as_ref().filter(|_| self.desired.existing.is_some()).map_or(self.name.as_ref(), |current| current.name.as_str()).to_owned();
        let desired = self.desired(state, parent, &name, current.as_ref())?;
        let (acquisition, gateway) =
            operation.acquire(current, self.desired.existing.is_some(), false, |gateway| gateway.id.to_string(), async |_| api.create_nat(&desired).await, state, lock).await?;
        if !gateway.attached(desired.placement) || gateway.region != self.region || desired.egress.is_some_and(|ip| gateway.public_ip().is_some_and(|found| found != ip)) {
            return Err(operation.refuse("the native NAT gateway belongs to another location, subnet or fixed address"));
        }
        let (id, gateway) = match gateway.active() && gateway.size != desired.size {
            false => (acquisition, gateway),
            true => {
                let id = match (acquisition.action, state.journal().get(&acquisition).and_then(Operation::outcome)) {
                    (_, Some(OperationOutcome::Rejected { reason })) => return Err(operation.refuse(reason)),
                    (OperationAction::Resize, None) => acquisition,
                    (OperationAction::Create, None) => {
                        receive(state, lock, &acquisition, gateway.id.to_string(), &gateway).await?;
                        return Err(operation.refuse("the created NAT gateway has a different capacity"));
                    }
                    _ => {
                        let observed = NatRequest { size: gateway.size, ..desired.clone() };
                        operation.settle(&acquisition, gateway.id.to_string(), &gateway, gateway.ready(&observed), state, lock).await?;
                        let resized = operation.operation(OperationAction::Resize);
                        state.journal().get(&resized).and_then(Operation::outcome).is_none().ok_or_else(|| operation.refuse("the gateway changed after this revision resized it"))?;
                        lock.intend(state, &resized, Timestamp::now(), None).await?;
                        resized
                    }
                };
                receive(state, lock, &id, gateway.id.to_string(), &gateway).await?;
                (id, api.resize_nat(&gateway, desired.size, desired.timeouts).await?)
            }
        };
        operation.settle(&id, gateway.id.to_string(), &gateway, gateway.ready(&desired), state, lock).await?;
        Ok(gateway)
    }

    fn desired<'request>(&'request self, state: &EnvironmentState, parent: &Instance, name: &'request str, current: Option<&NatGateway>) -> Result<NatRequest<'request>, DeploymentError> {
        let uplink = self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4);
        let segment = segment(state, self.network, uplink)?;
        let vpc = uuid(self.network, &parent.id)?;
        let subnet = Some(uuid(self.network, &segment.id)?);
        let default_gateway = self.desired.existing.is_some()
            && current.is_some_and(|gateway| {
                gateway.attachments.iter().any(|attachment| {
                    let placement = attachment.placement;
                    placement.vpc == vpc && placement.subnet == subnet && placement.default_gateway
                })
            });
        Ok(NatRequest {
            name,
            region: self.region,
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: NatPlacement { vpc, subnet, default_gateway },
            egress: self.desired.address,
            timeouts: Default::default(),
        })
    }

    async fn route(
        &self,
        accounts: &Accounts<'_>,
        revision: Revision,
        parent: &Instance,
        planned: &Network,
        gateway: &NatGateway,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<(), DeploymentError> {
        let native = segment(state, self.network, self.subnet.cidr)?;
        let api = SubnetRoutes::digitalocean(accounts, &parent.id, &native.id)?;
        let current = api.observe().await?;
        let destination = Ipv4Net::default();
        let target = OperationTarget::SubnetRoute { network: self.network.clone(), subnet: self.subnet.cidr, destination: IpNet::V4(destination) };
        let found = routes::own(&current, destination, self.network)?;
        let prior = planned.routes.get(&self.subnet.cidr).map(|routes| routes::own(routes, destination, self.network)).transpose()?.flatten();
        (found == prior).ok_or_else(|| refuse(self.network, "the subnet default route changed after planning"))?;
        let targets = BTreeSet::from([RouteTarget::NatGateway(gateway.id)]);
        let inherited = current.iter().filter(|route| route.destination_cidr == destination && route.modifiable != Some(true));
        let inherited = inherited.map(|route| &route.target_urns).eq([&targets]);
        match found.is_none() && inherited {
            true => Ok(()),
            false => routes::reconcile(&api, (revision, target), destination, found, &targets, self.network, state, lock).await,
        }
    }
}

pub(super) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    id: &OperationId,
) -> Result<bool, DeploymentError> {
    let Some(held) = state.journal().get(id).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity, .. }) = held.receipts().last() else { return Ok(false) };
    match &id.target {
        OperationTarget::Peering { network, peer } => {
            let Some(declared) =
                environment.networks.iter().find(|declared| (declared.name == *network && declared.peers.contains(peer)) || (declared.name == *peer && declared.peers.contains(network)))
            else {
                return Ok(false);
            };
            let Some(NetworkProvider::Digitalocean { credential, .. }) = &declared.provider else { return Ok(false) };
            let account = Account::connect(&accounts.scope(credential.as_ref()), declared.name.as_ref())?;
            let name = edge_label(backend, environment, network, peer)?;
            let members = [uuid(network, &vpc(state, network)?.id)?, uuid(peer, &vpc(state, peer)?.id)?];
            let Some(found) = account.peering(uuid(network, identity)?).await?.filter(|found| found.name == name.as_ref() && found.connects(members)) else { return Ok(false) };
            receive(state, lock, id, found.id.to_string(), &found).await?;
        }
        OperationTarget::Nat { network, subnet } => {
            let Some(declared) = environment.networks.iter().find(|declared| declared.name == *network) else { return Ok(false) };
            let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &declared.provider else { return Ok(false) };
            let Some(subnet) = declared.subnets.iter().find(|item| item.cidr == *subnet) else { return Ok(false) };
            let Some(desired) = &subnet.nat else { return Ok(false) };
            let account = Account::connect(&accounts.scope(credential.as_ref()), network.as_ref())?;
            let Some(found) = account.nat(uuid(network, identity)?).await? else { return Ok(false) };
            let parent = vpc(state, network)?;
            let request = Gateway { name: gateway_label(backend, environment, network, subnet.cidr)?, network, region, subnet, desired };
            let name = match desired.existing.is_some() {
                true => found.name.as_str(),
                false => request.name.as_ref(),
            };
            let desired = request.desired(state, &parent, name, Some(&found))?;
            let desired = match id.action {
                OperationAction::Adopt => NatRequest { size: found.size, ..desired },
                _ => desired,
            };
            match found.ready(&desired) {
                true => receive(state, lock, id, found.id.to_string(), &found).await?,
                false => return Ok(false),
            }
        }
        _ => return Ok(false),
    }
    lock.finish(state, id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(true)
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

fn vpc(state: &EnvironmentState, network: &Name) -> Result<Instance, DeploymentError> {
    retained::<Instance>(state, &OperationTarget::VirtualNetwork(network.clone()))?.filter(|instance| instance.ready).ok_or_else(|| refuse(network, "no ready VPC receipt was recorded"))
}

fn segment(state: &EnvironmentState, network: &Name, subnet: IpNet) -> Result<Instance, DeploymentError> {
    retained::<Instance>(state, &OperationTarget::Subnet { network: network.clone(), subnet })?
        .filter(|instance| instance.ready)
        .ok_or_else(|| refuse(network, format!("no ready receipt was recorded for subnet {subnet}")))
}

fn uuid(network: &Name, value: &str) -> Result<Uuid, DeploymentError> { value.parse().map_err(|error| refuse(network, format!("the native DigitalOcean identity {value} is invalid: {error}"))) }

fn edge_label(backend: &Name, environment: &Environment, left: &Name, right: &Name) -> Result<Name, DeploymentError> {
    let [first, second] = match left.cmp(right) {
        core::cmp::Ordering::Greater => [right, left],
        _ => [left, right],
    };
    label(format_args!("{backend}/{}/peering/{first}/{second}", environment.id.name())).parse().map_err(|error| refuse(left, format!("the peering name is invalid: {error}")))
}

fn gateway_label(backend: &Name, environment: &Environment, network: &Name, cidr: IpNet) -> Result<Name, DeploymentError> {
    label(format_args!("{backend}/{}/nat/{network}/{cidr}", environment.id.name())).parse().map_err(|error| refuse(network, format!("the NAT name is invalid: {error}")))
}

fn keep(failures: &mut Vec<(Name, DeploymentError)>, name: &Name, result: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    match result {
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => {
            failures.push((name.clone(), error));
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}
