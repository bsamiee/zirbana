use futures::{StreamExt, TryStreamExt, stream};
use zirbana_accounts::{Discovery, ProviderError, Supplier};
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::{Lookup, Owner};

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
fn named(owner: uuid::Uuid) -> String { Lookup::Owner(owner).name(NAME).into_owned() }

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named_owner(name: &str) -> Option<Owner> { Owner::named(NAME, name) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
