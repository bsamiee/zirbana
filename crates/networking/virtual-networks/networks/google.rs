use core::future::ready;
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::network_peering::State as PeeringState;
use google_cloud_compute_v1::model::networks::{AddPeeringRequest, RemovePeeringRequest};
use google_cloud_compute_v1::model::subnetwork::State as SubnetworkState;
use google_cloud_compute_v1::model::{self, Instance, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, Native, Path, described, last, region_of, resource_path};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Discovery, Kind, Natives, Observation, Operation, Provider, ProviderError, Refusal, Submission, Supplier, present};

use super::{NAME, Networks, Reach, looped, named, named_owner, uncontended, untranslatable};
use crate::resources::{Connection, NatGateway, Network, Occupant, Peering, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Project {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let made = || spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create);
        let unfit = made().map(|(range, _)| range).find(|range| !range.addr().is_ipv4() || !(4..=29).contains(&range.prefix_len()));
        let unfit = unfit.map(|range| PROVIDER.refuse(range, Refusal::Unsupported("a new subnetwork needs an IPv4 range between /4 and /29")));
        let mut routes = spec.subnets.values().flat_map(|subnet| &subnet.routes);
        let shadowed = routes.find(|(destination, via)| via.is_some() && spec.subnets.keys().any(|range| range.contains(*destination)));
        let shadowed = shadowed.map(|(destination, _)| PROVIDER.refuse(destination, Refusal::Invalid("a static route cannot lead into a subnet of its network")));
        let unplaced = made().find(|(_, subnet)| subnet.location.is_none()).and_then(|_| region_of(self, &self.location).err());
        let shaped = untranslatable(PROVIDER, spec, |range, nat| {
            (nat.size.is_some() || nat.uplink.is_some_and(|uplink| uplink != range)).then_some(Refusal::Unsupported("Cloud NAT takes no size and no uplink"))
        });
        unfit.or(shadowed).or(shaped).or(unplaced).or_else(|| looped(PROVIDER, spec)).map_or(Ok(()), Err)
    }

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { Some(self) }

    fn routes_nat_gateways(&self) -> bool { false }

    fn admits(&self) -> Reach { Reach::Nothing }

    async fn occupants(&self, _: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        let is_inside = |native: &Instance| native.network_interfaces.iter().any(|held| held.subnetwork.as_deref().is_some_and(|link| resource_path(link) == subnet));
        let machines = Instance::list(self, None).try_filter(|native| ready(is_inside(native)));
        let machines = machines.and_then(async |native| Ok(Occupant::Machine(native.observation(true, ())?.identity)));
        let gateways = Supplier::<NatGateway>::list(self).try_filter(|found| ready(found.observed.placements.iter().any(|place| place.subnet.as_deref() == Some(subnet))));
        machines.chain(gateways.map_ok(|found| Occupant::NatGateway(found.identity.id))).try_collect().await
    }
}

fn linked(link: Option<&str>) -> String { link.map_or_default(resource_path).to_owned() }

fn mark(description: Option<&str>) -> Option<Uuid> { described(description)?.request() }

fn regional<N: Native>(project: &Project, region: &str, owner: Uuid) -> String { format!("projects/{}/regions/{region}/{}/{}", project.id, N::COLLECTION, named(owner)) }

async fn within<N: Native>(project: &Project, network: &str) -> Result<Vec<N>, ProviderError> { N::list(project, Some(format!("network eq \".*/{network}\""))).try_collect().await }

fn by_network<N: Native, T: zirbana_accounts::Resource>(project: &Project, network: fn(&N) -> Option<&str>, observe: fn(&str, &[N]) -> Vec<Observation<T>>) -> Discovery<'_, T> {
    let grouped = stream::once(N::list(project, None).try_collect::<Vec<_>>()).map_ok(move |natives| {
        let networks = natives.into_iter().into_group_map_by(|native| linked(network(native)));
        stream::iter(networks.into_iter().flat_map(|(id, held)| observe(&id, &held)).map(Ok).collect_vec())
    });
    grouped.try_flatten().boxed()
}

async fn together(writes: impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>> + Send) -> Result<Option<Operation>, ProviderError> {
    let (sent, refused): (Vec<_>, Vec<_>) = join_all(writes).await.into_iter().partition_result();
    match (refused.into_iter().min_by_key(ProviderError::is_rejected), sent.into_iter().flatten().next_back()) {
        (None, operation) => Ok(operation),
        (Some(error), None) => Err(error),
        (Some(error), Some(_)) => Err(error.unconfirmed()),
    }
}

async fn insert<N: Native + Clone + Sync>(project: &Project, name: &str, body: &N) -> Result<Option<Operation>, ProviderError> {
    match uncontended(is_contended, async || body.clone().insert(project, Path { place: Location::Global, name }).await).await {
        Err(error) if error.status().is_some_and(|status| status.as_u16() == 409) => Ok(None),
        made => made.map(Some),
    }
}

async fn remove<N: Native>(project: &Project, name: &str) -> Result<Option<Operation>, ProviderError> {
    present(uncontended(is_contended, async || N::delete(project, Path { place: Location::Global, name }).await).await)
}

fn is_contended(error: &ProviderError) -> bool {
    match error.status().map(|status| status.as_u16()) {
        Some(400) => ["There is a peering operation in progress", "is not ready"].into_iter().any(|reason| Report::new(error).to_string().contains(reason)),
        status => status == Some(412),
    }
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Project> for Network {
    type Native = model::Network;

    const ENDPOINT: &'static str = NAME;
    const MARKS: bool = false;

    async fn observe(_: &Project, native: model::Network) -> Result<Observation<Self>, ProviderError> { native.observation(true, Self::default()) }

    async fn create(project: &Project, _: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        project.insert(named(owner), model::Network::new().set_description(owner).set_auto_create_subnetworks(false)).await
    }
}

#[async_trait]
impl Kind<Project> for Subnet {
    type Native = Subnetwork;

    const ENDPOINT: &'static str = NAME;
    const MARKS: bool = false;

    fn id(project: &Project, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { subnetwork(project, wanted, owner).map(Some) }

    async fn observe(_: &Project, native: Subnetwork) -> Result<Observation<Self>, ProviderError> {
        let own = [&native.ip_cidr_range, &native.internal_ipv_6_prefix, &native.external_ipv_6_prefix].into_iter().flatten();
        let ranges = own.chain(native.secondary_ip_ranges.iter().filter_map(|range| range.ip_cidr_range.as_ref()));
        let prefixes = ranges.map(|range| range.parse()).collect::<Result<BTreeSet<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
        let ready = native.state.as_ref().is_none_or(|state| *state == SubnetworkState::Ready);
        native.observation(ready, Self { network: linked(native.network.as_deref()), prefixes, location: last(native.region.as_deref()), default: false })
    }

    async fn create(project: &Project, wanted: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = Subnetwork::new().set_description(owner).set_network(wanted.network).set_ip_cidr_range(wanted.prefix.to_string());
        project.insert(subnetwork(project, &wanted, owner)?, body).await
    }
}

fn subnetwork(project: &Project, wanted: &Segment<'_>, owner: Uuid) -> Result<String, ProviderError> {
    Ok(regional::<Subnetwork>(project, wanted.location.map_or_else(|| region_of(project, &project.location), Ok)?, owner))
}

// --- [PEERINGS]

#[async_trait]
impl Supplier<Peering> for Project {
    fn list(&self) -> Discovery<'_, Peering> { model::Network::list(self, None).map_ok(|native| stream::iter(peerings(&native).into_iter().map(Ok))).try_flatten().boxed() }

    async fn recover(&self, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Peering>>, ProviderError> {
        let native = Natives::<model::Network>::fetch(self, NAME, wanted.network).await?;
        let held = native.iter().flat_map(peerings).filter(|held| held.observed.remote == wanted.remote);
        Ok(held.max_by_key(|held| held.is_owned_by(owner)))
    }

    async fn create(&self, wanted: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = named(owner);
        let peering = NetworkPeering::new().set_name(&name).set_network(wanted.remote).set_exchange_subnet_routes(true).set_import_subnet_routes_with_public_ip(true);
        let call = AddPeeringRequest::new().set_network(model::Network::path(self, &self.location, wanted.network)?.name);
        let call = call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering));
        Ok(Submission::new(format!("{}/{name}", wanted.network), uncontended(is_contended, || call.clone().submit(self)).await?))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, _: &Observation<Peering>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn delete(&self, found: &Observation<Peering>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = RemovePeeringRequest::new().set_network(model::Network::path(self, &self.location, &found.observed.network)?.name);
        let call = call.set_body(NetworksRemovePeeringRequest::new().set_or_clear_name(found.name.clone()));
        present(uncontended(is_contended, || call.clone().submit(self)).await)
    }
}

fn peerings(native: &model::Network) -> Vec<Observation<Peering>> {
    let network = linked(native.self_link.as_deref());
    let observed = native.peerings.iter().map(|held| {
        let name = held.name.as_deref().unwrap_or_default();
        let state = if held.state == Some(PeeringState::Active) { State::Active } else { State::Pending };
        let id = format!("{network}/{name}");
        let found = Observation::new(&id, &id, named_owner(name), state == State::Active, Peering { network: network.clone(), remote: linked(held.network.as_deref()), state });
        Observation { name: Some(name.to_owned()), ..found }
    });
    observed.collect()
}
