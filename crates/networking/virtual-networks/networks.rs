use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Owner;
use zirbana_accounts::{Discovery, Observation, Provider, ProviderError, Refusal, Supplier};

use crate::resources::{Firewall, IngressRule, IpForwarding, NatGateway, Network, Occupant, Peering, Protocol, Resource, RouteTable, Subnet};
use crate::topology::{NatSpec, NetworkSpec, Source, SubnetSpec};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
const NAME: &str = "network";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    Nothing,
    Network,
    Peers,
}

#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    pub routes_nat_gateways: bool = true,
    pub routes_peerings: bool = false,
    pub assigns_ipv6: bool = false,
    pub admits: Reach = Reach::Peers,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Claim<'spec> {
    #[display("a new network of {}", _0.iter().format(", "))]
    Network(&'spec BTreeSet<IpNet>),
    #[display("the new subnet {_0}")]
    Subnet(IpNet, &'spec SubnetSpec),
    #[display("the NAT gateway of {_0}")]
    NatGateway(IpNet, &'spec NatSpec),
    #[display("the route of {subnet} to {destination}")]
    Route { subnet: IpNet, destination: IpNet, via: Option<&'spec str> },
    #[display("{_0}")]
    Ingress(&'spec IngressRule),
}

#[async_trait]
pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<NatGateway> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    fn capabilities(&self) -> Capabilities { Capabilities { .. } }

    fn fault(&self, spec: &NetworkSpec, claim: Claim<'_>) -> Option<Refusal>;

    async fn occupants(&self, network: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Networks + '_ {
    pub fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let subnet_claims = spec.subnets.iter().flat_map(|(range, subnet)| {
            let made = (subnet.source == Source::Create).then_some(Claim::Subnet(*range, subnet));
            let routes = subnet.routes.iter().map(move |(destination, via)| Claim::Route { subnet: *range, destination: *destination, via: via.as_deref() });
            made.into_iter().chain(subnet.nat.as_ref().map(|nat| Claim::NatGateway(*range, nat))).chain(routes)
        });
        let made = (spec.source == Source::Create).then_some(Claim::Network(&spec.prefixes));
        let mut claims = made.into_iter().chain(subnet_claims).chain(spec.ingress.iter().flatten().map(Claim::Ingress));
        let invalid = |claim: Claim<'_>| match claim {
            Claim::Ingress(IngressRule { protocol: Protocol::Tcp(ports) | Protocol::Udp(ports), .. }) if ports.first > ports.last => Some(Refusal::Invalid("the first port exceeds the last port")),
            Claim::Route { subnet, destination, via: Some(machine) } if self.provider() != Provider::Digitalocean && destination.prefix_len() == 0 => {
                let is_inside = spec.subnets.get(&subnet).is_some_and(|held| held.machines.contains(machine));
                is_inside.then_some(Refusal::Invalid("it leads to a machine inside the subnet, whose own traffic would come back to it"))
            }
            _ => None,
        };
        claims.find_map(|claim| Some(self.provider().refuse(claim, self.fault(spec, claim).or_else(|| invalid(claim))?))).map_or(Ok(()), Err)
    }

    pub fn discover(&self) -> Discovery<'_, Resource> {
        let held = stream::select_all([
            listed::<Network>(self),
            listed::<Subnet>(self),
            listed::<Firewall>(self),
            listed::<NatGateway>(self),
            listed::<Peering>(self),
            listed::<RouteTable>(self),
            listed::<IpForwarding>(self),
        ]);
        held.try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).boxed()
    }

    pub async fn contents(&self, network: &str) -> Result<Vec<Observation<Resource>>, ProviderError> {
        let is_inside = |found: &Observation<Resource>| match &found.observed {
            Resource::Subnet(subnet) => subnet.network == network && !subnet.default,
            Resource::Peering(peering) => [&peering.network, &peering.remote].into_iter().any(|end| end == network),
            Resource::NatGateway(gateway) => gateway.placements.iter().any(|placement| placement.network == network),
            _ => false,
        };
        let parts = [listed::<Subnet>(self), listed::<NatGateway>(self), listed::<Peering>(self)];
        let inside = stream::select_all(parts).try_filter(|found| ready(is_inside(found))).try_collect::<Vec<_>>().await?;
        let peers = inside.iter().filter_map(|found| found.observed.try_as_peering_ref()).filter(|peering| peering.network == network).map(|peering| peering.remote.clone()).collect::<BTreeSet<_>>();
        let is_returned = |found: &Observation<Resource>| found.observed.try_as_peering_ref().is_some_and(|peering| peers.contains(&peering.network));
        Ok(inside.into_iter().filter(|found| !is_returned(found)).collect())
    }

    pub async fn default_occupants(&self, network: &str) -> Result<Vec<Occupant>, ProviderError> {
        let defaults = Supplier::<Subnet>::list(self).try_filter(|found| ready(found.observed.default && found.observed.network == network));
        let inside = defaults.and_then(async |found| self.occupants(network, &found.identity.id).await).try_concat().await?;
        Ok(inside.into_iter().filter(|occupant| !matches!(occupant, Occupant::NatGateway(_))).collect())
    }
}

fn listed<T: zirbana_accounts::Resource>(supplier: &dyn Supplier<T>) -> Discovery<'_, Resource>
where Resource: From<T> {
    supplier.list().map_ok(|found| found.map(Resource::from)).boxed()
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named(owner: uuid::Uuid) -> String { Owner::name(NAME, owner) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
