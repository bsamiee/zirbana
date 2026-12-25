use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::network_peering::State as PeeringState;
use google_cloud_compute_v1::model::networks::{AddPeeringRequest, RemovePeeringRequest};
use google_cloud_compute_v1::model::subnetwork::State as SubnetworkState;
use google_cloud_compute_v1::model::{self, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, last, region_of, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Kind, Observation, Operation, Provider, ProviderError, Refusal, Submission, Supplier};

use super::{NAME, Networks, named, named_owner};
use crate::resources::{Connection, Network, Peering, Segment, State, Subnet};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Project {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        spec.subnets.keys().all(|range| range.addr().is_ipv4()).ok_or_else(|| PROVIDER.refuse("a VPC", Refusal::Unsupported("a subnetwork needs an IPv4 range")))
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

    fn id(project: &Project, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let region = wanted.location.map_or_else(|| region_of(project, &project.location), Ok)?;
        Ok(Some(format!("projects/{}/regions/{region}/subnetworks/{}", project.id, named(owner))))
    }

    async fn observe(_: &Project, native: Subnetwork) -> Result<Observation<Self>, ProviderError> {
        let own = [&native.ip_cidr_range, &native.internal_ipv_6_prefix, &native.external_ipv_6_prefix].into_iter().flatten();
        let ranges = own.chain(native.secondary_ip_ranges.iter().filter_map(|range| range.ip_cidr_range.as_ref()));
        let prefixes = ranges.map(|range| range.parse()).collect::<Result<BTreeSet<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
        let network = native.network.as_deref().map_or_default(resource_path).to_owned();
        let ready = native.state.as_ref().is_none_or(|state| *state == SubnetworkState::Ready);
        native.observation(ready, Self { network, prefixes, location: last(native.region.as_deref()), default: false })
    }

    async fn create(project: &Project, wanted: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = <Self as Kind<Project>>::id(project, &wanted, owner)?.unwrap_or_default();
        project.insert(id, Subnetwork::new().set_description(owner).set_network(wanted.network).set_ip_cidr_range(wanted.prefix.to_string())).await
    }
}

// --- [PEERINGS]

#[async_trait]
impl Supplier<Peering> for Project {
    fn list(&self) -> Discovery<'_, Peering> {
        let held = model::Network::list(self, None).map_ok(|native| {
            let network = native.self_link.as_deref().map_or_default(resource_path).to_owned();
            stream::iter(native.peerings.into_iter().map(move |held| Ok(peering(&network, &held))))
        });
        held.try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Peering>>, ProviderError> {
        let (name, network) = (named(owner), wanted.network);
        let found = model::Network::read(self, model::Network::path(self, &self.location, network)?).await?;
        Ok(found.and_then(|native| native.peerings.iter().find(|held| held.name.as_ref() == Some(&name)).map(|held| peering(network, held))))
    }

    async fn create(&self, wanted: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = named(owner);
        let peering = NetworkPeering::new().set_name(&name).set_network(wanted.remote).set_exchange_subnet_routes(true);
        let call = AddPeeringRequest::new().set_network(model::Network::path(self, &self.location, wanted.network)?.name);
        let operation = call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering)).submit(self).await?;
        Ok(Submission::new(format!("{}/{name}", wanted.network), operation))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, _: &Observation<Peering>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn delete(&self, found: &Observation<Peering>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = RemovePeeringRequest::new().set_network(model::Network::path(self, &self.location, &found.observed.network)?.name);
        call.set_body(NetworksRemovePeeringRequest::new().set_or_clear_name(found.name.clone())).submit(self).await.map(Some)
    }
}

fn peering(network: &str, native: &NetworkPeering) -> Observation<Peering> {
    let name = native.name.as_deref().unwrap_or_default();
    let state = match &native.state {
        Some(PeeringState::Active) => State::Active,
        Some(PeeringState::Inactive) => State::Pending,
        state => State::Other(state.as_ref().and_then(PeeringState::name).unwrap_or_default().to_owned()),
    };
    let remote = native.network.as_deref().map_or_default(resource_path).to_owned();
    let id = format!("{network}/{name}");
    let found = Observation::new(&id, &id, named_owner(name), state == State::Active, Peering { network: network.to_owned(), remote, state });
    Observation { name: Some(name.to_owned()), ..found }
}
