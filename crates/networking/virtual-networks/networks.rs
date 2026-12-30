use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join3, stream};
use ipnet::IpNet;
use itertools::Itertools;
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Owner;
use zirbana_accounts::{Discovery, ProviderError, Refusal, Supplier};

use crate::resources::{
    Firewall, IngressRule, IpForwarding, Ipv6Access, Ipv6Ranges, NatGateway, NatGatewayCapabilities, Network, NetworkCapabilities, Occupant, Peering, Resource, RouteTable, Subnet,
};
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

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Claim<'spec> {
    #[display("a new network of {}", _0.iter().format(", "))]
    Network(&'spec BTreeSet<IpNet>),
    #[display("the new subnet {_0}")]
    Subnet(IpNet, &'spec SubnetSpec),
    #[display("the {access} IPv6 range of {subnet}")]
    Ipv6 { subnet: IpNet, access: Ipv6Access },
    #[display("the NAT gateway of {_0}")]
    NatGateway(IpNet, &'spec NatSpec),
    #[display("the route of {subnet} to {destination}")]
    Route { subnet: IpNet, destination: IpNet, via: Option<&'spec str> },
    #[display("{_0}")]
    Ingress(&'spec IngressRule),
}

#[async_trait]
pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<NatGateway> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    fn fault(&self, spec: &NetworkSpec, claim: Claim<'_>) -> Option<Refusal>;

    async fn occupants(&self, network: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError>;

    async fn check_gateway_zone(&self, _: Option<&str>) -> Result<(), ProviderError> { Ok(()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Networks + '_ {
    pub fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let subnet_claims = spec.subnets.iter().flat_map(|(range, subnet)| {
            let made = (subnet.source == Source::Create).then_some(Claim::Subnet(*range, subnet));
            let routes = subnet.routes.iter().map(move |(destination, via)| Claim::Route { subnet: *range, destination: *destination, via: via.as_deref() });
            let ipv6 = subnet.ipv6.map(|access| Claim::Ipv6 { subnet: *range, access });
            made.into_iter().chain(ipv6).chain(subnet.nat.as_ref().map(|nat| Claim::NatGateway(*range, nat))).chain(routes)
        });
        let made = (spec.source == Source::Create).then_some(Claim::Network(&spec.prefixes));
        let mut claims = made.into_iter().chain(subnet_claims).chain(spec.ingress.iter().flatten().map(Claim::Ingress));
        let NetworkCapabilities { exempts_next_hops, ipv6, .. } = Supplier::<Network>::capabilities(self);
        let NatGatewayCapabilities { takes_uplink, .. } = Supplier::<NatGateway>::capabilities(self);
        let invalid = |claim: Claim<'_>| match claim {
            Claim::Route { subnet, destination, via: Some(machine) } if !exempts_next_hops && destination.prefix_len() == 0 => {
                let is_inside = spec.subnets.get(&subnet).is_some_and(|held| held.machines.contains(machine));
                is_inside.then_some(Refusal::Invalid("it leads to a machine inside the subnet, whose own traffic would come back to it"))
            }
            Claim::Ipv6 { access, .. } => Ipv6Ranges::fault(ipv6, access, spec.ipv6),
            Claim::NatGateway(_, nat) if nat.uplink.is_some() && !takes_uplink => Some(Refusal::Unsupported("the provider puts no NAT gateway into a subnet. Leave out its uplink")),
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

    pub async fn contents(&self, network: &str) -> Result<Vec<Occupant>, ProviderError> {
        let subnets = Supplier::<Subnet>::list(self).try_filter(|found| ready(found.observed.network == network)).try_collect::<Vec<_>>();
        let gateways = Supplier::<NatGateway>::list(self).try_filter(|found| ready(found.observed.placements.iter().any(|place| place.network == network))).try_collect::<Vec<_>>();
        let peerings = Supplier::<Peering>::list(self).try_filter(|found| ready([&found.observed.network, &found.observed.remote].into_iter().any(|end| end == network))).try_collect::<Vec<_>>();
        let (subnets, gateways, peerings) = join3(subnets, gateways, peerings).await;
        let peerings = peerings?;
        let (defaults, separate) = subnets?.into_iter().partition::<Vec<_>, _>(|found| found.observed.default);
        let remotes = peerings.iter().filter(|found| found.observed.network == network).map(|found| found.observed.remote.clone()).collect::<BTreeSet<_>>();
        let peerings = peerings.into_iter().filter(|found| !remotes.contains(&found.observed.network)).map(|found| Occupant::Peering(found.identity.id));
        let inside = stream::iter(defaults).then(async |found| self.occupants(network, &found.identity.id).await).try_concat().await?;
        let inside = inside.into_iter().filter(|occupant| !matches!(occupant, Occupant::NatGateway(_)));
        let parts = separate.into_iter().map(|found| Occupant::Subnet(found.identity.id)).chain(gateways?.into_iter().map(|found| Occupant::NatGateway(found.identity.id)));
        Ok(parts.chain(peerings).chain(inside).collect())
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
