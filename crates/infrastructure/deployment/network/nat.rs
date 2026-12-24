use core::task::Poll;
use std::collections::BTreeMap;

use ipnet::{IpNet, Ipv4Net};
use serde_json::Value;
use zirbana::names::Name;
use zirbana::network::{Nat, Subnet};
use zirbana_accounts::{Observation, Progress, ProviderError, Submission};
use zirbana_provisioning::change::{Action, Key};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::{Policy, Provisioning};
use zirbana_provisioning::reconciler::{Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::nat_gateways::{NatGateway, NatGateways, NatSpec, NatState, Placement, TimeoutSeconds};
use zirbana_virtual_networks::networks::{self, Lookup};
use zirbana_virtual_networks::routes::{NextHop, Route, RouteTable};

use super::provider_network::{ProviderNetwork, acquisition};
use super::routes::{self, SubnetRoutes};
use super::{Network, Topology, allocated, keep, label, refuse, segment, settled};
use crate::DeploymentError;
use crate::errors::refused;
use crate::record::{Deployed, history, provisioning};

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

    async fn read(&self, known: Option<zirbana_accounts::Lookup<'_>>) -> Result<Option<NatGateway>, ProviderError> {
        let id = self.desired.existing.as_deref().or(match known {
            Some(zirbana_accounts::Lookup::Id(id)) => Some(id),
            _ => None,
        });
        self.api.read(id.map_or(Lookup::Owner(&self.name), Lookup::Id)).await
    }

    async fn ensure(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, parent: &networks::Network) -> Result<Option<NatGateway>, DeploymentError> {
        let target = OperationTarget::Nat { network: self.network.clone(), subnet: self.subnet.cidr };
        let placement = self.placement(&run.journal.state(), parent)?;
        let is_placed = |found: &NatGateway| self.spec(&placement, Some(found)).is_ok_and(|spec| found.matches(&NatSpec { size: found.size, ..spec }));
        let (action, repetition) = acquisition(self.desired.existing.is_some());
        let read = async |known: Option<zirbana_accounts::Lookup<'_>>| match self.read(known).await? {
            Some(found) if !matches!(found.state, NatState::Provisioning | NatState::Active) => Err(refused(&target, "is no longer provisioning or active")),
            found => Ok(found.map(|found| Observation::new(found.id.clone(), found.id.clone(), None, found.is_active(), found))),
        };
        let allocation = Reconciler::new(
            repetition,
            &read,
            |found, _| found.is_some_and(|found| is_placed(&found.observed)),
            async |found, _| match found {
                None => Ok(Submission::new(self.api.create(&self.spec(&placement, None)?).await?.id, None)),
                Some(found) if found.observed.state == NatState::Provisioning => Ok(Submission { id: None, operation: None }),
                Some(_) => Err(refused(&target, "belongs to another subnet or fixed address")),
            },
            async |_| Ok(Progress::Finished),
        );
        let Some(gateway) = allocation.ensure(run, Key { address: target.clone(), action }, Value::Null.into()).await?.map(|found| found.observed) else { return Ok(None) };
        let desired = self.spec(&placement, Some(&gateway))?;
        let resizing = run.journal.state().journal().unsettled_for(&target, OperationAction::Resize).is_some();
        if !resizing && (gateway.size == desired.size || run.policy == Policy::Observe) {
            return Ok(Some(gateway));
        }
        let resize = Reconciler::new(
            Repetition::Conditional,
            read,
            |found, _| found.is_some_and(|found| found.observed.matches(&desired)),
            async |found: Option<&Observation<NatGateway>>, _| {
                let found = found.ok_or_else(|| refused(&target, "no longer exists"))?;
                Ok(Submission::new(self.api.update(&found.observed, desired.size, desired.timeouts).await?.id, None))
            },
            async |_| Ok(Progress::Finished),
        );
        match resize.converge(run, Key { address: target.clone(), action: Action::Resize }, Value::Null.into()).await?.1 {
            Poll::Ready(found) => Ok(found.map(|found| found.observed)),
            Poll::Pending => Ok(None),
        }
    }

    fn placement(&self, state: &Snapshot<Deployed>, parent: &networks::Network) -> Result<Placement, DeploymentError> {
        let (_, segment) = segment(state, self.network, self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4))?;
        Ok(Placement { network: parent.id.clone(), subnet: Some(segment.id), default_gateway: false })
    }

    fn spec(&self, placement: &Placement, current: Option<&NatGateway>) -> Result<NatSpec, DeploymentError> {
        let adopted = current.filter(|_| self.desired.existing.is_some());
        let default = Placement { default_gateway: true, ..placement.clone() };
        Ok(NatSpec {
            name: adopted.map_or_else(|| self.name.clone(), |gateway| gateway.name.clone()),
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: current.filter(|gateway| gateway.placements.contains(&default)).map_or_else(|| placement.clone(), |_| default),
            public_ip: self.desired.address,
            timeouts: TimeoutSeconds::default(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn default_route() -> IpNet { Ipv4Net::default().into() }

fn inherited_default(table: &RouteTable) -> impl Iterator<Item = &Route> { table.inherited.iter().filter(|route| route.destination == default_route()) }

pub(super) fn routes_through(table: &RouteTable, gateway: &NatGateway) -> Result<bool, DeploymentError> {
    let uses_gateway = |route: &Route| route.ready && matches!(&route.next_hop, Some(NextHop::NatGateway(id)) if id == &gateway.id);
    Ok(match routes::find(table, default_route())? {
        Some(route) => route.managed && uses_gateway(route),
        None => inherited_default(table).any(uses_gateway),
    })
}

fn name(topology: &Topology<'_>, network: &Name, subnet: IpNet) -> String { label(format_args!("{}/{}/nat/{network}/{subnet}", topology.backend, topology.environment.id.name())) }

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>) -> Result<BTreeMap<IpNet, Option<NatGateway>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for subnet in &vpc.declared.subnets {
        if let Some(gateway) = Gateway::of(topology, vpc, subnet)? {
            observed.insert(subnet.cidr, gateway.read(None).await?);
        }
    }
    Ok(observed)
}

pub(super) async fn find(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>, state: &Snapshot<Deployed>, subnet: IpNet) -> Result<Option<NatGateway>, DeploymentError> {
    let Some(api) = vpc.networks.nat_gateways() else { return Ok(None) };
    let network = &vpc.declared.name;
    let held = history(state, &OperationTarget::Nat { network: network.clone(), subnet })?;
    let name = name(topology, network, subnet);
    let known = match held.lookup() {
        Some(zirbana_accounts::Lookup::Id(id)) => Lookup::Id(id),
        Some(zirbana_accounts::Lookup::Owner(_)) | None => Lookup::Owner(&name),
    };
    Ok(api.read(known).await?)
}

pub(super) async fn reconcile(topology: &Topology<'_>, planned: &BTreeMap<Name, Network>, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for declared in topology.environment.networks.iter().filter(|network| network.subnets.iter().any(|subnet| subnet.nat.is_some())) {
        let name = &declared.name;
        let Some(vpc) = topology.open(declared).await? else { continue };
        for subnet in &declared.subnets {
            let Some(gateway) = Gateway::of(topology, &vpc, subnet)? else { continue };
            let applied = async {
                let (parent, actual) = segment(&run.journal.state(), name, subnet.cidr)?;
                let api = vpc.subnet(&parent, subnet).routes(&actual);
                let planned = planned.get(name).and_then(|network| network.routes.get(&subnet.cidr));
                let before = api.read().await?;
                let destination = default_route();
                let expected = routes::find(&before, destination)?;
                if let Some(planned) = planned {
                    (expected == routes::find(planned, destination)? && inherited_default(&before).eq(inherited_default(planned)))
                        .ok_or_else(|| refuse(name, format!("the default route of {} changed after planning", subnet.cidr)))?;
                }
                let Some(created) = gateway.ensure(run, &parent).await? else { return Ok(()) };
                let hop = NextHop::NatGateway(created.id);
                let table = api.read().await?;
                let current = routes::find(&table, destination)?;
                (current == expected).ok_or_else(|| refuse(name, format!("the explicit default route of {} changed while deploying NAT", subnet.cidr)))?;
                if current.is_none() && inherited_default(&table).any(|route| route.ready && route.next_hop.as_ref() == Some(&hop)) {
                    return Ok(());
                }
                SubnetRoutes { network: name, subnet: subnet.cidr, routes: &api }.route(run, destination, &hop, None).await.map(drop)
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
    let run = provisioning(claim, id.revision, None);
    Ok(gateway.ensure(&run, &parent).await?.is_some())
}
