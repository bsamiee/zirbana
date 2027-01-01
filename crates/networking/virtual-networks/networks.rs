use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join3, stream};
#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Owner;
use zirbana_accounts::{Discovery, ProviderError, Refusal, Supplier};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::{Observation, Provider};

use crate::resources::{Firewall, IpForwarding, NatGateway, Network, Occupant, Peering, Resource, RouteTable, Subnet};
use crate::topology::{NetworkSpec, Part};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod azure;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
const NAME: &str = "network";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Networks: Supplier<Network> + Supplier<Subnet> + Supplier<Firewall> + Supplier<NatGateway> + Supplier<Peering> + Supplier<RouteTable> + Supplier<IpForwarding> {
    async fn occupants(&self, network: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError>;
    async fn check_gateway_zone(&self, _: Option<&str>) -> Result<(), ProviderError> { Ok(()) }
    fn refusals(&self, _: &NetworkSpec) -> Vec<(Part, Refusal)> { Vec::new() }
}

impl dyn Networks + '_ {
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
        held.try_filter(|found| ready(self.location().contains(&found.location))).boxed()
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed<T: zirbana_accounts::Resource>(supplier: &dyn Supplier<T>) -> Discovery<'_, Resource>
where Resource: From<T> {
    supplier.list().map_ok(|found| found.map(Resource::from)).boxed()
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
async fn check_unused(tables: &dyn Supplier<RouteTable>, forwarding: &Observation<IpForwarding>) -> Result<(), ProviderError> {
    let IpForwarding { network, next_hops, .. } = &forwarding.observed;
    let leads = |table: &RouteTable| table.network == *network && table.routes.iter().chain(&table.inherited).filter_map(|route| route.next_hop.as_ref()).any(|hop| next_hops.contains(hop));
    let is_used = tables.list().try_any(|table| ready(leads(&table.observed))).await?;
    (!is_used).ok_or_else(|| tables.provider().refuse(&forwarding.identity.id, Refusal::State("a route still leads to the machine")))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
async fn reserved<T: Send>(
    provider: Provider,
    wanted: &BTreeSet<core::net::Ipv4Addr>,
    addresses: impl futures::Stream<Item = Result<(core::net::Ipv4Addr, T), ProviderError>> + Send,
) -> Result<Vec<T>, ProviderError> {
    let mut held = stream::iter((!wanted.is_empty()).then_some(addresses)).flatten().try_collect::<std::collections::BTreeMap<_, _>>().await?;
    wanted.iter().map(|ip| held.remove(ip).ok_or_else(|| provider.refuse(ip, Refusal::State("no address that the account reserved in this region has it")))).collect()
}

#[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
fn named(owner: uuid::Uuid) -> String { Owner::name(NAME, owner) }

#[cfg(any(feature = "azure", feature = "google"))]
fn part_name(owner: uuid::Uuid, part: impl core::fmt::Display) -> String { named(uuid::Uuid::new_v5(&owner, part.to_string().as_bytes())) }
