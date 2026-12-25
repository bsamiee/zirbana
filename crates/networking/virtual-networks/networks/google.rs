use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::network_peering::State as PeeringState;
use google_cloud_compute_v1::model::networks::{AddPeeringRequest, RemovePeeringRequest};
use google_cloud_compute_v1::model::subnetwork::State as SubnetworkState;
use google_cloud_compute_v1::model::{self, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, described, last, region_of, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Kind, Lookup, Natives, Observation, Operation, Provider, ProviderError, Refusal, Submission, Supplier};

use super::{NAME, Networks, Reach, named, named_owner};
use crate::resources::{Connection, Network, Peering, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Project {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let made = || spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create);
        let unfit = made().map(|(range, _)| range).find(|range| !range.addr().is_ipv4() || !(4..=29).contains(&range.prefix_len()));
        let mut routed = spec.subnets.values().flat_map(|subnet| &subnet.routes).filter(|(_, via)| via.is_some()).map(|(destination, _)| destination);
        let shadowed = routed.find(|destination| spec.subnets.keys().any(|range| range.contains(*destination)));
        match (unfit, shadowed) {
            (Some(range), _) => Err(PROVIDER.refuse(range, Refusal::Unsupported("a new subnetwork needs an IPv4 range between /4 and /29"))),
            (None, Some(destination)) => Err(PROVIDER.refuse(destination, Refusal::Invalid("a static route cannot lead into a subnet of its network"))),
            (None, None) if made().any(|(_, subnet)| subnet.location.is_none()) => region_of(self, &self.location).map(drop),
            (None, None) => Ok(()),
        }
    }

    fn admits(&self) -> Reach { Reach::Nothing }
}

fn linked(link: Option<&str>) -> String { link.map_or_default(resource_path).to_owned() }

fn mark(description: Option<&str>) -> Option<Uuid> { described(description)?.request() }

async fn within<N: Native>(project: &Project, network: &str) -> Result<Vec<N>, ProviderError> { N::list(project, Some(format!("network eq \".*/{network}\""))).try_collect().await }

fn by_network<N: Native, T: zirbana_accounts::Resource>(project: &Project, network: fn(&N) -> Option<&str>, observe: fn(&str, &[N]) -> Vec<Observation<T>>) -> Discovery<'_, T> {
    let grouped = stream::once(N::list(project, None).try_collect::<Vec<_>>()).map_ok(move |natives| {
        let networks = natives.into_iter().into_group_map_by(|native| linked(network(native)));
        stream::iter(networks.into_iter().flat_map(|(id, held)| observe(&id, &held)).map(Ok).collect_vec())
    });
    grouped.try_flatten().boxed()
}

async fn uncontended<Sent>(send: impl FnMut() -> Sent + Send) -> Result<Operation, ProviderError>
where Sent: Future<Output = Result<Operation, ProviderError>> + Send {
    let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(15)).with_total_delay(Some(Duration::from_mins(4)));
    send.retry(waits).when(is_contended).await
}

fn is_contended(error: &ProviderError) -> bool {
    match error.status().map(|status| status.as_u16()) {
        Some(400) => {
            let text = error.to_string();
            ["There is a peering operation in progress", "is not ready"].into_iter().any(|reason| text.contains(reason))
        }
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
    let region = wanted.location.map_or_else(|| region_of(project, &project.location), Ok)?;
    Ok(format!("projects/{}/regions/{region}/subnetworks/{}", project.id, named(owner)))
}

// --- [PEERINGS]

#[async_trait]
impl Supplier<Peering> for Project {
    fn list(&self) -> Discovery<'_, Peering> { model::Network::list(self, None).map_ok(|native| stream::iter(peerings(&native).into_iter().map(Ok))).try_flatten().boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Peering>>, ProviderError> {
        let held = match lookup {
            Lookup::Id(id) => stream::iter(peerings_of(self, id.rsplit_once('/').map_or(id, |(network, _)| network)).await?.into_iter().map(Ok)).boxed(),
            Lookup::Owner(_) => <Self as Supplier<Peering>>::list(self),
        };
        lookup.select(PROVIDER, held).await
    }

    async fn recover(&self, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Peering>>, ProviderError> {
        let held = peerings_of(self, wanted.network).await?.into_iter().filter(|held| held.observed.remote == wanted.remote);
        Ok(held.max_by_key(|held| held.is_owned_by(owner)))
    }

    async fn create(&self, wanted: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = named(owner);
        let peering = NetworkPeering::new().set_name(&name).set_network(wanted.remote).set_exchange_subnet_routes(true).set_import_subnet_routes_with_public_ip(true);
        let call = AddPeeringRequest::new().set_network(model::Network::path(self, &self.location, wanted.network)?.name);
        let call = call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering));
        Ok(Submission::new(format!("{}/{name}", wanted.network), uncontended(|| call.clone().submit(self)).await?))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, _: &Observation<Peering>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn delete(&self, found: &Observation<Peering>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = RemovePeeringRequest::new().set_network(model::Network::path(self, &self.location, &found.observed.network)?.name);
        let call = call.set_body(NetworksRemovePeeringRequest::new().set_or_clear_name(found.name.clone()));
        uncontended(|| call.clone().submit(self)).await.map(Some)
    }
}

async fn peerings_of(project: &Project, network: &str) -> Result<Vec<Observation<Peering>>, ProviderError> {
    Ok(<Project as Natives<model::Network>>::fetch(project, NAME, network).await?.as_ref().map_or_default(peerings))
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
