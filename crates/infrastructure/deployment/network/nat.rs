use std::collections::BTreeMap;

use ipnet::{IpNet, Ipv4Net};
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use zirbana::names::Name;
use zirbana::network::{Nat, Subnet};
use zirbana_accounts::ProviderError;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{Operation, OperationAction, OperationId, OperationTarget, Revision};
use zirbana_virtual_networks::nat_gateways::{NatGateway, NatGateways, NatSpec, Placement, TimeoutSeconds};
use zirbana_virtual_networks::networks::Lookup;
use zirbana_virtual_networks::routes::NextHop;
use zirbana_virtual_networks::{Outcome, networks};

use super::provider_network::ProviderNetwork;
use super::routes::{Journal, find};
use super::{Network, Resource, Topology, allocated, allocation, evidence, keep, label, refuse, segment, settle, settled};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [TYPES] ---------------------------------------------------------------------------

struct Gateway<'desired> {
    api: NatGateways,
    name: String,
    network: &'desired Name,
    subnet: &'desired Subnet,
    desired: &'desired Nat,
}

impl<'desired> Gateway<'desired> {
    fn of(topology: &Topology<'_>, vpc: &ProviderNetwork<'desired>, subnet: &'desired Subnet) -> Result<Option<Self>, DeploymentError> {
        let Some(desired) = &subnet.nat else { return Ok(None) };
        let network = &vpc.declared.name;
        let api = vpc.networks.nat_gateways().ok_or_else(|| refuse(network, "the declared provider has no NAT deployment path"))?;
        let name = name(topology, network, subnet.cidr);
        Ok(Some(Self { api, name, network, subnet, desired }))
    }

    async fn read(&self) -> Result<Option<NatGateway>, ProviderError> { self.api.read(self.desired.existing.as_deref().map_or(Lookup::Owner(&self.name), Lookup::Id)).await }

    async fn reconcile(&self, operation: Resource<'_>, parent: &networks::Network, current: Option<NatGateway>, claim: &mut Claim<'_, Deployed>) -> Result<NatGateway, DeploymentError> {
        let desired = self.spec(claim.state(), parent, current.as_ref())?;
        current.as_ref().is_none_or(|gateway| is_compatible(gateway, &desired)).ok_or_else(|| operation.refuse("belongs to another subnet or fixed address"))?;
        let (id, outcome) = operation.acquire(current, self.desired.existing.is_some(), |gateway| gateway.id.clone(), async |_| self.api.create(&desired).await.map(Outcome::Ready), claim).await?;
        let Outcome::Ready(gateway) = outcome else { return Err(operation.refuse("is awaiting its provider")) };
        if !gateway.is_active() || gateway.size == desired.size {
            settle(claim, &id, self.network, (&gateway.id, &gateway), gateway.matches(&desired)).await?;
            return Ok(gateway);
        }
        let resize = match (id.action, claim.state().journal().get(&id).and_then(Operation::outcome)) {
            (OperationAction::Resize, None) => id,
            (OperationAction::Create, None) => {
                claim.receive(&id, evidence(&gateway.id, &gateway)?).await?;
                return Err(operation.refuse("was created with a different capacity"));
            }
            _ => {
                settle(claim, &id, self.network, (&gateway.id, &gateway), gateway.matches(&NatSpec { size: gateway.size, ..desired.clone() })).await?;
                operation.operation(OperationAction::Resize)
            }
        };
        claim.state().journal().get(&resize).and_then(Operation::outcome).is_none().ok_or_else(|| operation.refuse("changed after this revision resized it"))?;
        claim.dispatch(&resize, Timestamp::now(), None, evidence(&gateway.id, &gateway)?).await?;
        let resized = self.api.update(&gateway, desired.size, desired.timeouts).await?;
        settle(claim, &resize, self.network, (&resized.id, &resized), resized.matches(&desired)).await?;
        Ok(resized)
    }

    fn spec(&self, state: &Snapshot<Deployed>, parent: &networks::Network, current: Option<&NatGateway>) -> Result<NatSpec, DeploymentError> {
        let (_, segment) = segment(state, self.network, self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4))?;
        let placement = Placement { network: parent.id.clone(), subnet: Some(segment.id), default_gateway: true };
        let adopted = current.filter(|_| self.desired.existing.is_some());
        Ok(NatSpec {
            name: adopted.map_or_else(|| self.name.clone(), |gateway| gateway.name.clone()),
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: Placement { default_gateway: self.desired.existing.is_none() || adopted.is_some_and(|gateway| gateway.placements.contains(&placement)), ..placement },
            public_ip: self.desired.address,
            timeouts: TimeoutSeconds::default(),
        })
    }
}

fn is_compatible(gateway: &NatGateway, desired: &NatSpec) -> bool { gateway.is_placed(&desired.placement) && desired.public_ip.zip(gateway.public_ip()).is_none_or(|(ip, found)| ip == found) }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name(topology: &Topology<'_>, network: &Name, subnet: IpNet) -> String { label(format_args!("{}/{}/nat/{network}/{subnet}", topology.backend, topology.environment.id.name())) }

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>) -> Result<BTreeMap<IpNet, Option<NatGateway>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for subnet in &vpc.declared.subnets {
        if let Some(gateway) = Gateway::of(topology, vpc, subnet)? {
            observed.insert(subnet.cidr, gateway.read().await?);
        }
    }
    Ok(observed)
}

pub(super) async fn reconcile(topology: &Topology<'_>, planned: &BTreeMap<Name, Network>, revision: Revision, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for declared in topology.environment.networks.iter().filter(|network| network.subnets.iter().any(|subnet| subnet.nat.is_some())) {
        let name = &declared.name;
        let Some(vpc) = topology.open(declared).await? else { continue };
        let report = planned.get(name).ok_or_else(|| refuse(name, "no NAT gateway observations were recorded"))?;
        for subnet in &declared.subnets {
            let Some(gateway) = Gateway::of(topology, &vpc, subnet)? else { continue };
            let applied = async {
                let (parent, actual) = segment(claim.state(), name, subnet.cidr)?;
                let operation = Resource { network: name, networks: &vpc.networks, revision, target: OperationTarget::Nat { network: name.clone(), subnet: subnet.cidr } };
                let created = gateway.reconcile(operation, &parent, report.nat.get(&subnet.cidr).cloned().flatten(), claim).await?;
                let (destination, hop) = (IpNet::V4(Ipv4Net::default()), NextHop::NatGateway(created.id));
                let routes = vpc.subnet(&parent, subnet).routes(&actual);
                let table = routes.read().await?;
                let found = find(&table, destination)?;
                if found.is_none() && table.inherited.iter().any(|route| route.destination == destination && route.next_hop.as_ref() == Some(&hop)) {
                    return Ok(());
                }
                Journal { network: name, subnet: subnet.cidr, routes: &routes, revision, claim }.route(destination, &hop, found, None).await
            };
            let applied = timeout_at(deadline, applied).await.map_err(|_| refuse(name, "the NAT gateway did not converge before the deadline")).flatten();
            keep(&mut failures, name, applied)?;
        }
    }
    settled(failures)
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, held: &Operation, (network, prefix): (&Name, IpNet)) -> Result<bool, DeploymentError> {
    let Some(vpc) = topology.open(topology.declared(network)?).await? else { return Ok(false) };
    let Some(gateway) = vpc.declared_subnet(prefix).map(|subnet| Gateway::of(topology, &vpc, subnet)).transpose()?.flatten() else { return Ok(false) };
    let adopted = gateway.desired.existing.is_some();
    let recorded = allocation::<NatGateway>(held)?;
    match id.action {
        OperationAction::Create if !adopted => (),
        OperationAction::Adopt if adopted => (),
        OperationAction::Resize if recorded.is_some() => (),
        _ => return Ok(false),
    }
    let found = match &recorded {
        Some(recorded) => gateway.api.read(Lookup::Id(&recorded.id)).await?,
        None => gateway.read().await?,
    };
    let Some(found) = found else { return Ok(false) };
    let parent = allocated(claim.state(), network, &OperationTarget::VirtualNetwork(network.clone()))?;
    let desired = gateway.spec(claim.state(), &parent, Some(&found))?;
    let desired = if id.action == OperationAction::Adopt { NatSpec { size: found.size, ..desired } } else { desired };
    if !found.matches(&desired) {
        return Ok(false);
    }
    claim.complete(id, evidence(&found.id, &found)?, Timestamp::now()).await?;
    Ok(true)
}
