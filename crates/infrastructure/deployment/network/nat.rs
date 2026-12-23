use std::collections::BTreeMap;

use ipnet::{IpNet, Ipv4Net};
use zirbana::names::Name;
use zirbana::network::{Nat, Subnet};
use zirbana_accounts::{Progress, ProviderError};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::nat_gateways::{NatGateway, NatGateways, NatSpec, Placement, TimeoutSeconds};
use zirbana_virtual_networks::networks::{self, Lookup};
use zirbana_virtual_networks::routes::NextHop;

use super::provider_network::ProviderNetwork;
use super::routes::SubnetRoutes;
use super::{Topology, allocated, keep, label, refuse, segment, settled};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Steps, recorded, refused, submission};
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
        Ok(Some(Self { api, name: name(topology, network, subnet.cidr), network, subnet, desired }))
    }

    async fn read(&self) -> Result<Option<NatGateway>, ProviderError> { self.api.read(self.desired.existing.as_deref().map_or(Lookup::Owner(&self.name), Lookup::Id)).await }

    async fn ensure(&self, run: &mut Provisioning<'_, '_>, parent: &networks::Network) -> Result<Option<NatGateway>, DeploymentError> {
        let target = OperationTarget::Nat { network: self.network.clone(), subnet: self.subnet.cidr };
        let placement = self.placement(run.state(), parent)?;
        let is_placed = |found: &NatGateway| self.spec(&placement, Some(found)).is_ok_and(|spec| found.matches(&NatSpec { size: found.size, ..spec }));
        let birth = if self.desired.existing.is_some() { OperationAction::Adopt } else { OperationAction::Create };
        let steps = Steps::of(
            async |_| Ok(self.read().await?),
            |found, _| found.is_some_and(is_placed),
            async |found, _| match found {
                None => Ok(submission(self.api.create(&self.spec(&placement, None)?).await?.id, None)),
                Some(found) if !found.is_active() => Ok(submission(None, None)),
                Some(_) => Err(refused(&target, "belongs to another subnet or fixed address")),
            },
            async |_| Ok(Progress::Finished),
        );
        let Some(gateway) = run.ensure((&target, birth, false), steps).await? else { return Ok(None) };
        let desired = self.spec(&placement, Some(&gateway))?;
        if gateway.size == desired.size {
            return Ok(Some(gateway));
        }
        let resize = Steps::of(
            async |_| Ok(self.read().await?),
            |found, _| found.is_some_and(|found| found.matches(&desired)),
            async |found: Option<&NatGateway>, _| {
                let found = found.ok_or_else(|| refused(&target, "no longer exists"))?;
                Ok(submission(self.api.update(found, desired.size, desired.timeouts).await?.id, None))
            },
            async |_| Ok(Progress::Finished),
        );
        let resized = run.converge(&run.operation(&target, OperationAction::Resize), resize).await?;
        Ok(if resized.is_ready() { self.read().await? } else { None })
    }

    fn placement(&self, state: &Snapshot<Deployed>, parent: &networks::Network) -> Result<Placement, DeploymentError> {
        let (_, segment) = segment(state, self.network, self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4))?;
        Ok(Placement { network: parent.id.clone(), subnet: Some(segment.id), default_gateway: true })
    }

    fn spec(&self, placement: &Placement, current: Option<&NatGateway>) -> Result<NatSpec, DeploymentError> {
        let adopted = current.filter(|_| self.desired.existing.is_some());
        Ok(NatSpec {
            name: adopted.map_or_else(|| self.name.clone(), |gateway| gateway.name.clone()),
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: Placement { default_gateway: self.desired.existing.is_none() || adopted.is_some_and(|gateway| gateway.placements.contains(placement)), ..placement.clone() },
            public_ip: self.desired.address,
            timeouts: TimeoutSeconds::default(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn name(topology: &Topology<'_>, network: &Name, subnet: IpNet) -> String { label(format_args!("{}/{}/nat/{network}/{subnet}", topology.backend, topology.environment.id.name())) }

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>) -> Result<BTreeMap<IpNet, Option<NatGateway>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for subnet in &vpc.declared.subnets {
        if let Some(gateway) = Gateway::of(topology, vpc, subnet)? {
            observed.insert(subnet.cidr, gateway.read().await?);
        }
    }
    Ok(observed)
}

pub(super) async fn find(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>, state: &Snapshot<Deployed>, subnet: IpNet) -> Result<Option<NatGateway>, DeploymentError> {
    let Some(api) = vpc.networks.nat_gateways() else { return Ok(None) };
    let network = &vpc.declared.name;
    let recorded = recorded::<NatGateway>(state, &OperationTarget::Nat { network: network.clone(), subnet })?;
    let name = name(topology, network, subnet);
    Ok(api.read(recorded.as_ref().map_or(Lookup::Owner(&name), |held| Lookup::Id(&held.id))).await?)
}

pub(super) async fn reconcile(topology: &Topology<'_>, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for declared in topology.environment.networks.iter().filter(|network| network.subnets.iter().any(|subnet| subnet.nat.is_some())) {
        let name = &declared.name;
        let Some(vpc) = topology.open(declared).await? else { continue };
        for subnet in &declared.subnets {
            let Some(gateway) = Gateway::of(topology, &vpc, subnet)? else { continue };
            let applied = async {
                let (parent, actual) = segment(run.state(), name, subnet.cidr)?;
                let Some(created) = gateway.ensure(run, &parent).await? else { return Ok(()) };
                let (destination, hop) = (IpNet::V4(Ipv4Net::default()), NextHop::NatGateway(created.id));
                let routes = vpc.subnet(&parent, subnet).routes(&actual);
                let table = routes.read().await?;
                let inherits = table.inherited.iter().any(|route| route.destination == destination && route.next_hop.as_ref() == Some(&hop));
                if inherits && super::routes::find(&table, destination)?.is_none() {
                    return Ok(());
                }
                SubnetRoutes { network: name, subnet: subnet.cidr, routes: &routes }.route(run, destination, &hop, None).await.map(drop)
            };
            let applied = Box::pin(applied).await;
            keep(&mut failures, name, applied)?;
        }
    }
    settled(failures)
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, (network, prefix): (&Name, IpNet)) -> Result<bool, DeploymentError> {
    let Some(vpc) = topology.open(topology.declared(network)?).await? else { return Ok(false) };
    let Some(gateway) = vpc.declared_subnet(prefix).map(|subnet| Gateway::of(topology, &vpc, subnet)).transpose()?.flatten() else { return Ok(false) };
    if id.action == OperationAction::Retire {
        return Ok(false);
    }
    let parent = allocated(claim.state(), network, &vpc.target())?;
    let mut run = Provisioning { claim, revision: id.revision, deadline: None };
    Ok(gateway.ensure(&mut run, &parent).await?.is_some())
}
