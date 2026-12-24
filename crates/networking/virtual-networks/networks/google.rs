use core::future::ready;
use core::iter;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::network_peering::State as PeeringState;
use google_cloud_compute_v1::model::subnetwork::State as SubnetworkState;
use google_cloud_compute_v1::model::{self, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, Subnetwork};
use google_cloud_gax::error::Error;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, resource_path, submitted};
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission};

use super::{Capability, Desired, NAME, Networks, Request, UNSUPPORTED, named_owner, rule_name};
use crate::resources::{Network, Peering, Resource, State, Subnet};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! submit {
    ($account:expr, $location:expr, $call:expr, $attempt:expr, $operation:literal) => {{
        let answer = $call.set_project(&$account.id).set_request_id($attempt.to_string()).send().await;
        $crate::networks::google::accepted($account, &$location, answer, $operation)
    }};
}

use submit;

#[async_trait]
impl Networks for Project {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::SubnetsHoldRanges | Capability::TagsMembers) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        spec.subnets.keys().all(|range| range.addr().is_ipv4()).ok_or_else(|| PROVIDER.refuse("a VPC", Refusal::Unsupported("a subnetwork needs an IPv4 range")))
    }

    fn list(&self) -> Discovery<'_, Resource> {
        let networks = async {
            let listed = items(vpcs(self).await?.list().set_project(&self.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list VPCs"));
            Ok(listed.map_ok(|native| stream::iter(contents(&native))).try_flatten())
        };
        let firewalls = async { Ok(stream::iter(firewall::firewalls(firewall::list(self).await?))) };
        let tables = async { Ok(stream::iter(routes::tables(routes::list(self).await?))) };
        stream::select_all([
            stream::once(networks).try_flatten().boxed(),
            subnetworks_listed(self).map(|native| subnet(&native?)).boxed(),
            stream::once(firewalls).try_flatten().boxed(),
            stream::once(tables).try_flatten().boxed(),
        ])
        .boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        match &request.desired {
            Desired::Network(_) => native(self, &request.lookup().name(NAME)).await?.map(|native| network(&native)).transpose(),
            Desired::Subnet { location, .. } => read_subnet(self, request, *location).await,
            Desired::Peering { .. } => {
                let name = request.lookup().name(NAME);
                let held = native(self, request.network_id()).await?;
                let found = held.as_ref().and_then(|native| native.peerings.iter().find(|peering| peering.name.as_deref() == Some(&*name)));
                Ok(found.map(|native| peering(request.network_id(), native)))
            }
            Desired::Firewall { subnets } => firewall::read(self, request, subnets).await.map(Some),
            Desired::RouteTable { subnet, members, .. } => routes::read(self, request, subnet, members).await.map(Some),
            Desired::IpForwarding { subnet, machine } => routes::ip_forwarding(self, request.network_id(), subnet, machine).await.map(Some),
            Desired::Ingress { .. } | Desired::NatGateway { .. } => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let lookup = request.lookup();
        let name = lookup.name(NAME);
        let operation = match &request.desired {
            Desired::Network(_) => {
                let body = model::Network::new().set_name(&*name).set_description(request.owner.to_string()).set_auto_create_subnetworks(false);
                submit!(self, compute_engine::Location::Global, vpcs(self).await?.insert().set_body(body), attempt, "create the VPC").map(Some)
            }
            Desired::Subnet { prefix, location } => {
                let region = location.or(self.location.region.as_deref()).ok_or_else(|| PROVIDER.refuse(lookup, "a subnetwork needs a region"))?;
                let body = Subnetwork::new().set_name(&*name).set_description(request.owner.to_string()).set_network(request.network_id()).set_ip_cidr_range(prefix.to_string());
                let call = subnetworks(self).await?.insert().set_region(region).set_body(body);
                submit!(self, compute_engine::Location::Region(region.to_owned()), call, attempt, "create the subnetwork").map(Some)
            }
            Desired::Peering { remote, .. } if found.is_none() => {
                let peering = NetworkPeering::new().set_name(&*name).set_network(*remote).set_exchange_subnet_routes(true);
                let call = vpcs(self).await?.add_peering().set_network(network_name(self, request.network_id())?).set_body(NetworksAddPeeringRequest::new().set_network_peering(peering));
                submit!(self, compute_engine::Location::Global, call, attempt, "add the VPC peering").map(Some)
            }
            Desired::Peering { .. } => Ok(None),
            Desired::Firewall { subnets } => firewall::put(self, request, subnets, found, attempt).await.map(Some),
            Desired::Ingress { rule, .. } => firewall::open(self, request, *rule, attempt).await.map(Some),
            Desired::RouteTable { routes, members, .. } => routes::put(self, request, routes, members, attempt).await,
            Desired::IpForwarding { .. } | Desired::NatGateway { .. } => Err(PROVIDER.refuse(lookup, UNSUPPORTED)),
        }?;
        Ok(Submission::new(name, operation))
    }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        let operation = match (&found.observed, &found.owner) {
            (Resource::Network(_), _) => submit!(self, compute_engine::Location::Global, vpcs(self).await?.delete().set_network(network_name(self, id)?), attempt, "delete the VPC").map(Some),
            (Resource::Subnet(_), _) => {
                let (region, name) = regional(id).ok_or_else(|| missing(id))?;
                let call = subnetworks(self).await?.delete().set_region(region).set_subnetwork(name);
                submit!(self, compute_engine::Location::Region(region.to_owned()), call, attempt, "delete the subnetwork").map(Some)
            }
            (Resource::Peering(peering), _) => {
                let name = id.rsplit_once('/').map_or(id.as_str(), |(_, name)| name);
                let call = vpcs(self).await?.remove_peering().set_network(network_name(self, &peering.network)?).set_body(NetworksRemovePeeringRequest::new().set_name(name));
                submit!(self, compute_engine::Location::Global, call, attempt, "remove the VPC peering").map(Some)
            }
            (Resource::Firewall(firewall), Some(Owner::Request(owner))) => firewall::delete(self, *owner, firewall, attempt).await,
            (Resource::Ingress(rule), Some(Owner::Request(owner))) => firewall::close(self, &rule_name(*owner, rule), attempt).await,
            (Resource::RouteTable(table), _) => match table.routes.iter().find(|route| route.owned) {
                Some(route) => routes::delete(self, &route.id, attempt).await.map(Some),
                None => Ok(None),
            },
            _ => Err(PROVIDER.refuse(id, UNSUPPORTED)),
        }?;
        Ok(Submission::new(id, operation))
    }
}

async fn vpcs(account: &Project) -> Result<client::Networks, ProviderError> { account.client.open(client::Networks::builder()).await }

async fn subnetworks(account: &Project) -> Result<client::Subnetworks, ProviderError> { account.client.open(client::Subnetworks::builder()).await }

async fn native(account: &Project, id: &str) -> Result<Option<model::Network>, ProviderError> {
    optional(vpcs(account).await?.get().set_project(&account.id).set_network(network_name(account, id)?).send().await, "read the VPC")
}

fn subnetworks_listed(account: &Project) -> BoxStream<'_, Result<Subnetwork, ProviderError>> {
    let listed = async {
        let regions = items(subnetworks(account).await?.aggregated_list().set_project(&account.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list subnetworks"));
        Ok(regions.map_ok(|(_, region)| stream::iter(region.subnetworks.into_iter().map(Ok))).try_flatten())
    };
    stream::once(listed).try_flatten().boxed()
}

async fn read_subnet(account: &Project, request: &Request<'_>, location: Option<&str>) -> Result<Option<Observation<Resource>>, ProviderError> {
    let lookup = request.lookup();
    let name = lookup.name(NAME);
    let region = regional(&name).map(|(region, _)| region).or(location).or(account.location.region.as_deref());
    let is_asked = |found: &Observation<Resource>| {
        let is_placed = found.observed.try_as_subnet_ref().is_some_and(|subnet| subnet.network == request.network_id() && region.is_none_or(|region| subnet.location.as_deref() == Some(region)));
        is_placed && (found.name.as_deref() == Some(&*name) || matches!(lookup, Lookup::Id(id) if resource_path(id) == found.identity.id))
    };
    let named = subnetworks_listed(account).map(|native| subnet(&native?)).try_filter(|found| ready(is_asked(found)));
    PROVIDER.unique(lookup, named.try_collect::<Vec<_>>().await?)
}

fn accepted(account: &Project, location: &compute_engine::Location, answer: Result<model::Operation, Error>, action: &'static str) -> Result<Operation, ProviderError> {
    answer.map_err(write_error(action)).and_then(|answer| submitted(&account.id, location, answer))
}

fn network_name<'id>(account: &Project, id: &'id str) -> Result<&'id str, ProviderError> {
    match resource_path(id).rsplit_once('/') {
        None => Ok(id),
        Some((parent, name)) => (parent == format!("projects/{}/global/networks", account.id)).then_some(name).ok_or_else(|| PROVIDER.refuse(id, "it is in another project")),
    }
}

fn contents(native: &model::Network) -> Vec<Result<Observation<Resource>, ProviderError>> {
    let found = network(native);
    let id = found.as_ref().map_or_default(|found| found.identity.id.clone());
    let peerings = native.peerings.iter().map(|held| Ok(peering(&id, held)));
    iter::once(found).chain(peerings).collect()
}

fn network(native: &model::Network) -> Result<Observation<Resource>, ProviderError> {
    let prefixes = native.internal_ipv_6_range.iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
    observed(native.name.as_deref(), native.self_link.as_deref(), native.id, None, true, Network { prefixes, ..Network::default() }.into())
}

fn subnet(native: &Subnetwork) -> Result<Observation<Resource>, ProviderError> {
    let ranges = [&native.ip_cidr_range, &native.internal_ipv_6_prefix, &native.external_ipv_6_prefix].into_iter().flatten();
    let secondary = native.secondary_ip_ranges.iter().filter_map(|range| range.ip_cidr_range.as_ref());
    let prefixes = ranges.chain(secondary).map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode address ranges"))?;
    let region = native.region.as_deref().and_then(|link| link.rsplit_once('/')).map(|(_, region)| region.to_owned());
    let network = native.network.as_deref().map_or_default(resource_path).to_owned();
    let ready = native.state.as_ref().is_none_or(|state| *state == SubnetworkState::Ready);
    observed(native.name.as_deref(), native.self_link.as_deref(), native.id, region.clone(), ready, Subnet { network, prefixes, location: region, default: false }.into())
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

fn observed(name: Option<&str>, link: Option<&str>, id: Option<u64>, region: Option<String>, ready: bool, resource: Resource) -> Result<Observation<Resource>, ProviderError> {
    let (name, (link, immutable)) = name.zip(link.zip(id)).ok_or_else(|| missing(name.unwrap_or("a network resource")))?;
    let found = Observation::new(resource_path(link), immutable.to_string(), named_owner(name), ready, resource);
    Ok(Observation { name: Some(name.to_owned()), location: Location { region, zone: None }, ..found })
}

fn regional(id: &str) -> Option<(&str, &str)> {
    let (scope, name) = resource_path(id).rsplit_once("/subnetworks/")?;
    Some((scope.rsplit_once("/regions/")?.1, name))
}

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
