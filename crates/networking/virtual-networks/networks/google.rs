use core::future::ready;
use core::net::{IpAddr, Ipv6Addr};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::networks::{self, AddPeeringRequest, RemovePeeringRequest};
use google_cloud_compute_v1::model::subnetwork::{Ipv6AccessType, StackType};
use google_cloud_compute_v1::model::{self, Instance, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork, subnetworks};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{Location, Native, Path, current, described, last, region_of, resource_path};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Kind, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier, present, uncontended,
};

use super::{Claim, NAME, Networks, named};
use crate::resources::{Ipv6Access, Ipv6Assignment, Ipv6Ranges, NatGateway, Network, NetworkCapabilities, NetworkRanges, Occupant, Peering, PeeringRequest, Reach, State, Subnet, SubnetRequest};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod policies;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const INTERNAL_IPV6: IpNet = IpNet::new_assert(IpAddr::V6(Ipv6Addr::new(0xFD20, 0, 0, 0, 0, 0, 0, 0)), 20);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Project {
    fn fault(&self, spec: &NetworkSpec, claim: Claim<'_>) -> Option<Refusal> {
        Some(match claim {
            Claim::Subnet(range, _) if !range.addr().is_ipv4() || !(4..=29).contains(&range.prefix_len()) => Refusal::Unsupported("a new subnetwork needs an IPv4 range between /4 and /29"),
            Claim::Subnet(_, subnet) if subnet.location.is_none() => return region_of(self, &self.location).err()?.refusal(),
            Claim::NatGateway(_, nat) if nat.size.is_some() => Refusal::Unsupported("Cloud NAT takes no size"),
            Claim::Route { destination, via: Some(_), .. } if spec.subnets.keys().any(|range| range.contains(&destination)) =>
                Refusal::Invalid("a static route cannot lead into a subnet of its network"),
            _ => return None,
        })
    }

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

fn regional_resource_path<N: Native>(project: &Project, region: &str, owner: Uuid) -> String { format!("projects/{}/regions/{region}/{}/{}", project.id, N::COLLECTION, named(owner)) }

async fn list_in_network<N: Native>(project: &Project, network: &str) -> Result<Vec<N>, ProviderError> { N::list(project, Some(format!("network eq \".*/{network}\""))).try_collect().await }

fn discover_by_network<N: Native, T: zirbana_accounts::Resource>(project: &Project, network: fn(&N) -> Option<&str>, observe: fn(&str, &[N]) -> Vec<Observation<T>>) -> Discovery<'_, T> {
    let grouped = stream::once(N::list(project, None).try_collect::<Vec<_>>()).map_ok(move |natives| {
        let networks = natives.into_iter().into_group_map_by(|native| linked(network(native)));
        stream::iter(networks.into_iter().flat_map(|(id, held)| observe(&id, &held)).map(Ok).collect_vec())
    });
    grouped.try_flatten().boxed()
}

async fn insert<N: Native>(project: &Project, name: &str, body: N) -> Result<Option<Operation>, ProviderError> {
    match body.insert(project, Path { place: Location::Global, name }).await {
        Err(error) if error.status().is_some_and(|status| status.as_u16() == 409) => Ok(None),
        made => made.map(Some),
    }
}

async fn remove<N: Native>(project: &Project, name: &str) -> Result<Option<Operation>, ProviderError> { present(N::delete(project, Path { place: Location::Global, name }).await) }

fn is_stale(error: &ProviderError) -> bool { error.status().is_some_and(|status| status.as_u16() == 412) }

// --- [NETWORKS]

#[async_trait]
impl Kind<Project> for Network {
    type Native = model::Network;

    const ENDPOINT: &'static str = NAME;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn capabilities() -> NetworkCapabilities { NetworkCapabilities { ranges: NetworkRanges::OfSubnets, ipv6: Some(Ipv6Ranges::Internal { within: INTERNAL_IPV6 }), admits: Reach::Nothing, .. } }

    async fn observe(_: &Project, native: model::Network) -> Result<Observation<Self>, ProviderError> {
        let prefixes = native.internal_ipv_6_range.iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
        native.observation(true, Self { prefixes, ..Self::default() })
    }

    async fn create(project: &Project, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = model::Network::new().set_description(owner).set_auto_create_subnetworks(false).set_enable_ula_internal_ipv_6(spec.ipv6);
        project.insert::<Self, _>(&spec, owner, body).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, _: &&NetworkSpec, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = networks::PatchRequest::new().set_network(model::Network::at(project, found)?.name).set_body(model::Network::new().set_enable_ula_internal_ipv_6(true));
        call.submit(project).await.map(Some)
    }
}

#[async_trait]
impl Kind<Project> for Subnet {
    type Native = Subnetwork;

    const ENDPOINT: &'static str = NAME;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn id(project: &Project, wanted: &SubnetRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let region = wanted.location.map_or_else(|| region_of(project, &project.location), Ok)?;
        Ok(Some(regional_resource_path::<Subnetwork>(project, region, owner)))
    }

    async fn observe(_: &Project, native: Subnetwork) -> Result<Observation<Self>, ProviderError> {
        let own = [&native.ip_cidr_range, &native.internal_ipv_6_prefix, &native.external_ipv_6_prefix].into_iter().flatten();
        let ranges = own.chain(native.secondary_ip_ranges.iter().filter_map(|range| range.ip_cidr_range.as_ref()));
        let prefixes = ranges.map(|range| range.parse()).collect::<Result<BTreeSet<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
        let ready = native.state.as_ref().is_none_or(|state| *state == model::subnetwork::State::Ready);
        let ipv6 = native.ipv_6_access_type.as_ref().filter(|_| native.stack_type == Some(StackType::Ipv4Ipv6)).and_then(|access| match access {
            Ipv6AccessType::Internal => Some(Ipv6Access::Internal),
            Ipv6AccessType::External => Some(Ipv6Access::External),
            _ => None,
        });
        native.observation(ready, Self { network: linked(native.network.as_deref()), prefixes, ipv6, location: last(native.region.as_deref()), default: false })
    }

    async fn create(project: &Project, wanted: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = Subnetwork::new().set_description(owner).set_network(wanted.network).set_ip_cidr_range(wanted.prefix.to_string());
        project.insert::<Self, _>(&wanted, owner, numbered(body, wanted.ipv6)).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, wanted: &SubnetRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let send = async || {
            let (path, native) = current::<Subnetwork, _>(project, found).await?;
            let body = numbered(Subnetwork::new().set_or_clear_fingerprint(native.fingerprint), wanted.ipv6);
            subnetworks::PatchRequest::new().set_region(path.place.name()).set_subnetwork(path.name).set_body(body).submit(project).await
        };
        uncontended(project.limits(), is_stale, send).await.map(Some)
    }
}

fn numbered(native: Subnetwork, ipv6: Ipv6Assignment) -> Subnetwork {
    match ipv6 {
        Ipv6Assignment::Unmanaged | Ipv6Assignment::Absent => native,
        Ipv6Assignment::Access(Ipv6Access::Internal) => native.set_stack_type(StackType::Ipv4Ipv6).set_ipv_6_access_type(Ipv6AccessType::Internal),
        Ipv6Assignment::Access(Ipv6Access::External) => native.set_stack_type(StackType::Ipv4Ipv6).set_ipv_6_access_type(Ipv6AccessType::External),
    }
}

// --- [PEERINGS]

#[async_trait]
impl Supplier<Peering> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Peering> { model::Network::list(self, None).map_ok(|native| stream::iter(peerings(&native).into_iter().map(Ok))).try_flatten().boxed() }

    async fn find_order(&self, wanted: &PeeringRequest<'_>, owner: Uuid) -> Result<Option<Observation<Peering>>, ProviderError> {
        let native = Natives::<model::Network>::fetch(self, NAME, wanted.network).await?;
        let held = native.iter().flat_map(peerings).filter(|held| held.observed.remote == wanted.remote);
        Ok(held.max_by_key(|held| held.is_owned_by(owner)))
    }

    async fn create(&self, wanted: PeeringRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = named(owner);
        let peering = NetworkPeering::new().set_name(&name).set_network(wanted.remote).set_exchange_subnet_routes(true).set_import_subnet_routes_with_public_ip(true);
        let call = AddPeeringRequest::new().set_network(model::Network::path(self, &self.location, wanted.network)?.name);
        let call = call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering));
        Ok(Submission::new(format!("{}/{name}", wanted.network), call.submit(self).await?))
    }

    async fn apply(&self, _: &Observation<Peering>, _: &PeeringRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn delete(&self, found: &Observation<Peering>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = RemovePeeringRequest::new().set_network(model::Network::path(self, &self.location, &found.observed.network)?.name);
        let call = call.set_body(NetworksRemovePeeringRequest::new().set_or_clear_name(found.name.clone()));
        present(call.submit(self).await)
    }
}

fn peerings(native: &model::Network) -> Vec<Observation<Peering>> {
    let network = linked(native.self_link.as_deref());
    let observed = native.peerings.iter().map(|held| {
        let name = held.name.as_deref().unwrap_or_default();
        let state = if held.state == Some(model::network_peering::State::Active) { State::Active } else { State::Pending };
        let id = format!("{network}/{name}");
        let found = Observation::new(&id, &id, Owner::named(NAME, name), state == State::Active, Peering { network: network.clone(), remote: linked(held.network.as_deref()), state });
        Observation { name: Some(name.to_owned()), ..found }
    });
    observed.collect()
}
