use core::future::ready;
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
#[cfg(any(feature = "aws", feature = "digitalocean"))]
use itertools::Itertools;
use zirbana_accounts::{Discovery, Observation, ProviderError, Supplier};
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::{Owner, Provider, Standing};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    Nothing,
    Network,
    Peers,
}

pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { None }

    fn routes_peerings(&self) -> bool { false }

    fn admits(&self) -> Reach { Reach::Peers }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Networks + '_ {
    pub fn discover(&self) -> Discovery<'_, Resource> {
        fn placed<T: zirbana_accounts::Resource>(supplier: &dyn Supplier<T>) -> Discovery<'_, Resource>
        where Resource: From<T> {
            supplier.discover().map_ok(|found| found.map(Resource::from)).boxed()
        }
        let held = [placed::<Network>(self), placed::<Subnet>(self), placed::<Firewall>(self), placed::<Peering>(self), placed::<RouteTable>(self), placed::<IpForwarding>(self)]
            .into_iter()
            .chain(self.nat_gateways().map(placed));
        stream::select_all(held).boxed()
    }

    pub async fn contents(&self, network: &str) -> Result<Vec<Observation<Resource>>, ProviderError> {
        let is_inside = |found: &Observation<Resource>| match &found.observed {
            Resource::Subnet(subnet) => subnet.network == network && !subnet.default,
            Resource::Peering(peering) => [&peering.network, &peering.remote].into_iter().any(|end| end == network),
            Resource::NatGateway(gateway) => gateway.placements.iter().any(|placement| placement.network == network),
            _ => false,
        };
        let parts = [listed::<Subnet>(self), listed::<Peering>(self)].into_iter().chain(self.nat_gateways().map(listed));
        let inside = stream::select_all(parts).try_filter(|found| ready(is_inside(found))).try_collect::<Vec<_>>().await?;
        let peers = inside.iter().filter_map(|found| found.observed.try_as_peering_ref()).filter(|peering| peering.network == network).map(|peering| peering.remote.clone()).collect::<BTreeSet<_>>();
        let is_returned = |found: &Observation<Resource>| found.observed.try_as_peering_ref().is_some_and(|peering| peering.network != network && peers.contains(&peering.network));
        Ok(inside.into_iter().filter(|found| !is_returned(found)).collect())
    }
}

fn listed<T: zirbana_accounts::Resource>(supplier: &dyn Supplier<T>) -> Discovery<'_, Resource>
where Resource: From<T> {
    supplier.list().map_ok(|found| found.map(Resource::from)).boxed()
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn held<T: zirbana_accounts::Resource>(found: Observation<T>, wanted: &T::Change<'_>, provider: Provider) -> Option<Observation<T>> {
    Some(found).filter(|found| found.owner.is_some() || T::compare(found, wanted, provider) == Standing::Settled)
}

#[cfg(any(feature = "aws", feature = "digitalocean"))]
fn each(is_begun: bool, writes: impl IntoIterator<Item = impl Future<Output = Result<(), ProviderError>>>) -> impl Future<Output = Result<bool, ProviderError>> {
    let written = futures::future::join_all(writes);
    async move {
        let (done, refused): (Vec<()>, Vec<_>) = written.await.into_iter().partition_result();
        let has_begun = is_begun || !done.is_empty();
        refused.into_iter().next().map_or(Ok(has_begun), |error| Err(if has_begun { error.unconfirmed() } else { error }))
    }
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named(owner: uuid::Uuid) -> String { Owner::name(NAME, owner) }

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named_owner(name: &str) -> Option<Owner> { Owner::named(NAME, name) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
