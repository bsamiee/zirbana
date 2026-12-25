use core::future::ready;
#[cfg(any(feature = "digitalocean", feature = "google"))]
use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
#[cfg(any(feature = "digitalocean", feature = "google"))]
use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use ipnet::IpNet;
#[cfg(any(feature = "aws", feature = "digitalocean"))]
use itertools::Itertools;
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Owner;
#[cfg(any(feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Standing;
use zirbana_accounts::{Discovery, Observation, ProviderError, Supplier};
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::{Provider, Refusal};

use crate::resources::{Firewall, IpForwarding, NatGateway, Network, Occupant, Peering, Resource, RouteTable, Subnet};
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use crate::topology::NatSpec;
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

#[async_trait]
pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { None }

    fn routes_nat_gateways(&self) -> bool { true }

    fn routes_peerings(&self) -> bool { false }

    fn assigns_ipv6(&self) -> bool { false }

    fn admits(&self) -> Reach { Reach::Peers }

    async fn occupants(&self, network: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Networks + '_ {
    pub fn discover(&self) -> Discovery<'_, Resource> {
        let held = [listed::<Network>(self), listed::<Subnet>(self), listed::<Firewall>(self), listed::<Peering>(self), listed::<RouteTable>(self), listed::<IpForwarding>(self)];
        let held = stream::select_all(held.into_iter().chain(self.nat_gateways().map(listed)));
        held.try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).boxed()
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

#[cfg(any(feature = "digitalocean", feature = "google"))]
fn held<T: zirbana_accounts::Resource>(found: Observation<T>, wanted: &T::Change<'_>, provider: Provider) -> Option<Observation<T>> {
    Some(found).filter(|found| found.owner.is_some() || T::compare(found, wanted, provider) == Standing::Settled)
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn looped(provider: Provider, spec: &NetworkSpec) -> Option<ProviderError> {
    let mut outward = spec.subnets.iter().flat_map(|(range, subnet)| subnet.routes.iter().map(move |route| (range, subnet, route)));
    let looped = outward.find(|(_, subnet, (destination, via))| destination.prefix_len() == 0 && via.as_ref().is_some_and(|machine| subnet.machines.contains(machine)));
    looped.map(|(range, ..)| provider.refuse(range, Refusal::Invalid("its default route leads to a machine inside it, whose own traffic would come back to it")))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn untranslatable(provider: Provider, spec: &NetworkSpec, fault: impl Fn(IpNet, &NatSpec) -> Option<Refusal>) -> Option<ProviderError> {
    let mut gateways = spec.subnets.iter().filter_map(|(range, subnet)| Some((*range, subnet.nat.as_ref()?)));
    gateways.find_map(|(range, nat)| Some(provider.refuse(format_args!("the NAT gateway of {range}"), fault(range, nat)?)))
}

#[cfg(any(feature = "digitalocean", feature = "google"))]
async fn uncontended<T, Sent>(is_contended: fn(&ProviderError) -> bool, send: impl FnMut() -> Sent + Send) -> Result<T, ProviderError>
where Sent: Future<Output = Result<T, ProviderError>> + Send {
    let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).with_total_delay(Some(Duration::from_mins(4)));
    send.retry(waits).when(is_contended).await
}

#[cfg(any(feature = "aws", feature = "digitalocean"))]
fn each(is_begun: bool, writes: impl IntoIterator<Item = impl Future<Output = Result<(), ProviderError>>>) -> impl Future<Output = Result<bool, ProviderError>> {
    let written = futures::future::join_all(writes);
    async move {
        let (done, refused): (Vec<()>, Vec<_>) = written.await.into_iter().partition_result();
        let has_begun = is_begun || !done.is_empty();
        let refused = refused.into_iter().min_by_key(ProviderError::is_rejected);
        refused.map_or(Ok(has_begun), |error| Err(if has_begun { error.unconfirmed() } else { error }))
    }
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named(owner: uuid::Uuid) -> String { Owner::name(NAME, owner) }

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named_owner(name: &str) -> Option<Owner> { Owner::named(NAME, name) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
