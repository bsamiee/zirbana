use core::future::ready;

use futures::{StreamExt, TryStreamExt, stream};
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Owner;
use zirbana_accounts::{Discovery, Observation, ProviderError, Supplier};

use crate::resources::{Firewall, IpForwarding, NatGateway, Network, Peering, Resource, RouteTable, Subnet};
use crate::topology::NetworkSpec;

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

pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { None }

    fn routes_peerings(&self) -> bool { false }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Networks + '_ {
    pub async fn contents(&self, network: &str) -> Result<Vec<Observation<Resource>>, ProviderError> {
        let is_inside = |found: &Observation<Resource>| match &found.observed {
            Resource::Subnet(subnet) => subnet.network == network && !subnet.default,
            Resource::Peering(peering) => peering.network == network,
            Resource::NatGateway(gateway) => gateway.placements.iter().any(|placement| placement.network == network),
            Resource::Network(_) | Resource::Firewall(_) | Resource::Ingress(_) | Resource::IpForwarding(_) | Resource::RouteTable(_) => false,
        };
        self.discover().try_filter(|found| ready(is_inside(found))).try_collect().await
    }

    pub fn discover(&self) -> Discovery<'_, Resource> {
        fn found<T>(supplier: &dyn Supplier<T>) -> Discovery<'_, Resource>
        where
            T: zirbana_accounts::Resource,
            Resource: From<T>,
        {
            supplier.discover().map_ok(|found| found.map(Resource::from)).boxed()
        }
        let held = [found::<Network>(self), found::<Subnet>(self), found::<Firewall>(self), found::<Peering>(self), found::<RouteTable>(self), found::<IpForwarding>(self)];
        stream::select_all(held.into_iter().chain(self.nat_gateways().map(found))).boxed()
    }
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named(owner: uuid::Uuid) -> String { Owner::name(NAME, owner) }

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named_owner(name: &str) -> Option<Owner> { Owner::named(NAME, name) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
