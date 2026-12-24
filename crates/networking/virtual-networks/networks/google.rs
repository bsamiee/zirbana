use core::iter;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::network_peering::State as PeeringState;
use google_cloud_compute_v1::model::networks::{AddPeeringRequest, RemovePeeringRequest};
use google_cloud_compute_v1::model::subnetwork::State as SubnetworkState;
use google_cloud_compute_v1::model::{self, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork};
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Kind, Mutation, Native, last, resource_path};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Discovery, Location, Observation, Owner, Provider, ProviderError, Refusal, Submission};

use super::{Capability, Desired, NAME, Networks, Request, UNSUPPORTED, erase, found, named_owner, put, resources, rule_name};
use crate::resources::{Network, Peering, Resource, State, Subnet};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Project {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::SubnetsHoldRanges | Capability::TagsMembers) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        spec.subnets.keys().all(|range| range.addr().is_ipv4()).ok_or_else(|| PROVIDER.refuse("a VPC", Refusal::Unsupported("a subnetwork needs an IPv4 range")))
    }

    fn list(&self) -> Discovery<'_, Resource> {
        let networks = model::Network::list(self, None).map_ok(|native| stream::iter(contents(&native))).try_flatten();
        let subnets = Subnetwork::list(self, None).map(|native| subnet(&native?));
        let firewalls = firewall::list(self).map_ok(|rules| stream::iter(firewall::firewalls(rules).into_iter().map(Ok))).try_flatten_stream();
        let tables = routes::list(self).map_ok(|routes| stream::iter(routes::tables(routes).into_iter().map(Ok))).try_flatten_stream();
        stream::select_all([networks.boxed(), resources(subnets.boxed()), firewalls.boxed(), tables.boxed()]).boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        match &request.desired {
            Desired::Network(_) => found::<Network>(self, request.lookup()).await,
            Desired::Subnet(wanted) => found::<Subnet>(&placed(self, wanted), request.lookup()).await,
            Desired::Peering { .. } => {
                let (name, network) = (request.lookup().name(NAME), request.network_id());
                let held = model::Network::read(self, model::Network::path(self, &self.location, network)?).await?;
                let held = held.as_ref().and_then(|native| native.peerings.iter().find(|peering| peering.name.as_deref() == Some(&*name)));
                Ok(held.map(|native| peering(network, native)))
            }
            Desired::Firewall { subnets } => firewall::read(self, request, subnets).await.map(Some),
            Desired::RouteTable { subnet, members, .. } => routes::read(self, request, subnet, members).await.map(Some),
            Desired::IpForwarding { subnet, machine } => routes::ip_forwarding(self, request.network_id(), subnet, machine).await.map(Some),
            Desired::Ingress { .. } | Desired::NatGateway(_) => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, held: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let name = request.lookup().name(NAME);
        let operation = match &request.desired {
            Desired::Network(spec) => return put::<Network>(self, (request.owner, attempt), held, spec, spec).await,
            Desired::Subnet(wanted) => return put::<Subnet>(&placed(self, wanted), (request.owner, attempt), held, wanted, &wanted).await,
            Desired::Peering { remote, .. } if held.is_none() => {
                let peering = NetworkPeering::new().set_name(&*name).set_network(*remote).set_exchange_subnet_routes(true);
                let call = AddPeeringRequest::new().set_network(model::Network::path(self, &self.location, request.network_id())?.name);
                Some(call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering)).submit(self, attempt).await?)
            }
            Desired::Peering { .. } => None,
            Desired::Firewall { subnets } => Some(firewall::put(self, request, subnets, held, attempt).await?),
            Desired::Ingress { rule, .. } => Some(firewall::open(self, request, *rule, attempt).await?),
            Desired::RouteTable { routes, members, .. } => routes::put(self, request, routes, members, attempt).await?,
            Desired::IpForwarding { .. } | Desired::NatGateway(_) => return Err(PROVIDER.refuse(name, UNSUPPORTED)),
        };
        Ok(Submission::new(name, operation))
    }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        let operation = match (&found.observed, &found.owner) {
            (Resource::Network(network), _) => return erase(self, found, network, attempt).await,
            (Resource::Subnet(subnet), _) => return erase(self, found, subnet, attempt).await,
            (Resource::Peering(peering), _) => {
                let call = RemovePeeringRequest::new().set_network(model::Network::path(self, &self.location, &peering.network)?.name);
                let body = NetworksRemovePeeringRequest::new().set_name(id.rsplit_once('/').map_or(id.as_str(), |(_, name)| name));
                Some(call.set_body(body).submit(self, attempt).await?)
            }
            (Resource::Firewall(firewall), Some(Owner::Request(owner))) => firewall::delete(self, *owner, firewall, attempt).await?,
            (Resource::Ingress(rule), Some(Owner::Request(owner))) => firewall::close(self, &rule_name(*owner, rule), attempt).await?,
            (Resource::RouteTable(table), _) => match table.routes.iter().find(|route| route.owned) {
                Some(route) => Some(routes::delete(self, &route.id, attempt).await?),
                None => None,
            },
            _ => return Err(PROVIDER.refuse(id, UNSUPPORTED)),
        };
        Ok(Submission::new(id, operation))
    }
}

#[async_trait]
impl Kind for Network {
    type Native = model::Network;

    const PREFIX: &'static str = NAME;

    async fn observe(_: &Project, native: model::Network) -> Result<Observation<Self>, ProviderError> { network(&native) }

    async fn body(_: &Project, _: &str, _: &NetworkSpec, owner: Uuid) -> Result<model::Network, ProviderError> { Ok(model::Network::new().set_description(owner).set_auto_create_subnetworks(false)) }
}

#[async_trait]
impl Kind for Subnet {
    type Native = Subnetwork;

    const PREFIX: &'static str = NAME;

    async fn observe(_: &Project, native: Subnetwork) -> Result<Observation<Self>, ProviderError> { subnet(&native) }

    async fn body(_: &Project, _: &str, wanted: &Self, owner: Uuid) -> Result<Subnetwork, ProviderError> {
        Ok(Subnetwork::new().set_description(owner).set_network(&wanted.network).set_or_clear_ip_cidr_range(wanted.prefixes.first().map(ToString::to_string)))
    }
}

fn placed(account: &Project, wanted: &Subnet) -> Project {
    Project { location: Location { region: wanted.location.clone().or_else(|| account.location.region.clone()), zone: None }, ..account.clone() }
}

fn contents(native: &model::Network) -> Vec<Result<Observation<Resource>, ProviderError>> {
    let found = network(native);
    let id = found.as_ref().map_or_default(|found| found.identity.id.clone());
    let peerings = native.peerings.iter().map(|held| Ok(peering(&id, held)));
    iter::once(found.map(|found| found.map(Resource::from))).chain(peerings).collect()
}

fn network(native: &model::Network) -> Result<Observation<Network>, ProviderError> { native.observation(true, Network { prefixes: ranges(&native.internal_ipv_6_range)?, ..Network::default() }) }

fn subnet(native: &Subnetwork) -> Result<Observation<Subnet>, ProviderError> {
    let own = [&native.ip_cidr_range, &native.internal_ipv_6_prefix, &native.external_ipv_6_prefix].into_iter().flatten();
    let prefixes = ranges(own.chain(native.secondary_ip_ranges.iter().filter_map(|range| range.ip_cidr_range.as_ref())))?;
    let network = native.network.as_deref().map_or_default(resource_path).to_owned();
    let ready = native.state.as_ref().is_none_or(|state| *state == SubnetworkState::Ready);
    native.observation(ready, Subnet { network, prefixes, location: last(native.region.as_deref()), default: false })
}

fn ranges<'text>(stated: impl IntoIterator<Item = &'text String>) -> Result<BTreeSet<IpNet>, ProviderError> {
    stated.into_iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))
}

fn peering(network: &str, native: &NetworkPeering) -> Observation<Resource> {
    let name = native.name.as_deref().unwrap_or_default();
    let state = match &native.state {
        Some(PeeringState::Active) => State::Active,
        Some(PeeringState::Inactive) => State::Pending,
        state => State::Other(state.as_ref().and_then(PeeringState::name).unwrap_or_default().to_owned()),
    };
    let remote = native.network.as_deref().map_or_default(resource_path).to_owned();
    let id = format!("{network}/{name}");
    Observation::new(&id, &id, named_owner(name), state == State::Active, Peering { network: network.to_owned(), remote, state }.into())
}
