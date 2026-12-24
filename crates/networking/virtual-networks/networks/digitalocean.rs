use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Scope, Submission};

use super::{Capability, Desired, NAME, NetworkProvider, Request, named_owner};
use crate::resources::{IpForwarding, NatGateway, Network, NextHop, Peering, Placement, Resource, State, Subnet, TimeoutSeconds};
use crate::topology::{NatSpec, NetworkSpec};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const DROPLET: &str = "do:droplet:";

const NAT_GATEWAYS: &str = "vpc_nat_gateways";

const PEERINGS: &str = "vpc_peerings";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Networks(pub Team);

#[async_trait]
impl Scope for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.0.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.0.account().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.firewall_progress(operation).await }
}

#[async_trait]
impl NetworkProvider for Networks {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::RoutesNat | Capability::SubnetsHoldRanges) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let ranges = spec.subnets.keys().chain(&spec.prefixes);
        let is_usable = default_range(spec).is_some() && spec.subnets.keys().copied().all(|range| private_range(range).is_some());
        is_usable.ok_or_else(|| PROVIDER.refuse(ranges.format(", "), Refusal::Unsupported("a subnet needs a private IPv4 range between /16 and /28")))
    }

    fn discover(&self) -> Discovery<'_, Resource> {
        let client = &self.0.client;
        let networks = client.rows::<Vpc>(["vpcs"], []).and_then(async |vpc| {
            let id = vpc.id.clone();
            let listed = client.list::<Vpc>(["vpcs", &id, "subnets"], []).await?;
            let routes = join_all(listed.iter().map(|subnet| self.routes(&id, &subnet.id))).await;
            let tables = iter::zip(&listed, routes).map(|(subnet, routes)| Ok(routes::table(&id, &subnet.id, None, routes?)));
            let subnets = listed.iter().map(|subnet| Ok(subnet.subnet(&id, None)));
            Ok(stream::iter(iter::once(Ok(vpc.network())).chain(subnets).chain(tables).collect_vec()))
        });
        let firewalls = stream::once(self.firewalls()).map_ok(|found| stream::iter(found.into_iter().map(|native| Ok(native.observe())))).try_flatten();
        let gateways = client.rows::<NativeGateway>([NAT_GATEWAYS], []).map_ok(NativeGateway::observe);
        let peerings = client.rows::<NativePeering>([PEERINGS], []).map_ok(|native| native.observe(false));
        let is_here = |found: &Observation<Resource>| self.location().contains(PROVIDER, &found.location);
        stream::select_all([networks.try_flatten().boxed(), firewalls.boxed(), gateways.boxed(), peerings.boxed()]).try_filter(move |found| ready(is_here(found))).boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let (client, lookup, network) = (&self.0.client, request.lookup(), request.network_id());
        let name = lookup.name(NAME);
        let found = match &request.desired {
            Desired::Network(_) => match lookup {
                Lookup::Id(id) => client.find::<Single>(["vpcs", id]).await?.map(|answer| answer.vpc),
                Lookup::Owner(_) => PROVIDER.unique(lookup, client.list::<Vpc>(["vpcs"], []).await?.into_iter().filter(|vpc| vpc.name == name))?,
            }
            .map(Vpc::network),
            Desired::Subnet { prefix, .. } => {
                let is_default = |subnet: &Vpc| subnet.default == Some(true) && subnet.ip_range == *prefix;
                let is_asked = |subnet: &Vpc| match lookup {
                    Lookup::Id(id) => subnet.id == id,
                    Lookup::Owner(_) => subnet.name == name || is_default(subnet),
                };
                let found = PROVIDER.unique(lookup, client.list::<Vpc>(["vpcs", network, "subnets"], []).await?.into_iter().filter(is_asked))?;
                found.map(|native| native.subnet(network, Some(Owner::Request(request.owner))))
            }
            Desired::NatGateway { .. } => match lookup {
                Lookup::Id(id) => client.find::<GatewayAnswer>([NAT_GATEWAYS, id]).await?.map(|answer| answer.vpc_nat_gateway),
                Lookup::Owner(_) => PROVIDER.unique(lookup, client.list::<NativeGateway>([NAT_GATEWAYS], []).await?.into_iter().filter(|gateway| gateway.name == name))?,
            }
            .map(NativeGateway::observe),
            Desired::Peering { remote, accepts, .. } => {
                let connects = |peering: &NativePeering| [network, *remote].iter().all(|end| peering.vpc_ids.iter().any(|id| id == end));
                let found = client.list::<NativePeering>([PEERINGS], []).await?.into_iter().filter(connects);
                PROVIDER.unique(lookup, found)?.map(|native| native.observe(*accepts))
            }
            Desired::Firewall { .. } => return self.firewall(network, request.owner).await.map(Some),
            Desired::IpForwarding { machine, .. } => {
                let id = &machine.identity.id;
                let forwarding = IpForwarding { network: network.to_owned(), enabled: true, next_hops: BTreeSet::from([NextHop::Machine(id.clone())]) };
                Some(Observation::new(id, &machine.identity.immutable, None, true, forwarding.into()))
            }
            Desired::RouteTable { subnet, .. } => Some(routes::table(network, subnet, Some(request.owner), self.routes(network, subnet).await?)),
            Desired::Ingress { .. } => None,
        };
        found.as_ref().is_none_or(|found| self.location().contains(PROVIDER, &found.location)).ok_or_else(|| PROVIDER.refuse(lookup, "it is outside the selected region"))?;
        Ok(found)
    }

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, _: Uuid) -> Result<Submission, ProviderError> {
        let (client, network) = (&self.0.client, request.network_id());
        let name = request.lookup().name(NAME);
        match &request.desired {
            Desired::Network(spec) if found.is_none() => {
                let body = json!({ "name": name, "region": self.0.region()?, "ip_range": default_range(spec) });
                client.write::<Single>(Method::POST, ["vpcs"], &body).await.map(|created| Submission::new(created.vpc.id, None))
            }
            Desired::Subnet { prefix, .. } if found.is_none() => {
                let created = client.write::<SingleSubnet>(Method::POST, ["vpcs", network, "subnets"], &json!({ "name": name, "ip_range": prefix })).await?;
                Ok(Submission::new(created.vpc_subnet.id, None))
            }
            Desired::NatGateway { subnet, spec } => self.put_nat(&name, (network, subnet), spec, found).await,
            Desired::Peering { remote, accepts: false, .. } if found.is_none() => {
                let created = client.write::<PeeringAnswer>(Method::POST, [PEERINGS], &json!({ "name": name, "vpc_ids": [network, remote] })).await?;
                Ok(Submission::new(created.vpc_peering.id, None))
            }
            Desired::Peering { .. } | Desired::IpForwarding { .. } => Ok(Submission { id: None, operation: None }),
            Desired::Firewall { .. } => self.put_firewall(network, request.owner).await,
            Desired::Ingress { firewall, rule } => self.change_rule(Method::POST, firewall, *rule).await,
            Desired::RouteTable { subnet, routes, .. } => self.put_routes((network, subnet), routes, found).await,
            Desired::Network(_) | Desired::Subnet { .. } => Err(PROVIDER.refuse(name, Refusal::Unsupported("its address range cannot change"))),
        }
    }

    async fn delete(&self, found: &Observation<Resource>, _: Uuid) -> Result<Submission, ProviderError> {
        let (client, id) = (&self.0.client, found.identity.id.as_str());
        match &found.observed {
            Resource::Network(_) => client.delete(["vpcs", id]).await,
            Resource::Subnet(subnet) => client.delete(["vpcs", &subnet.network, "subnets", id]).await,
            Resource::NatGateway(_) => client.delete([NAT_GATEWAYS, id]).await,
            Resource::Peering(_) => client.delete([PEERINGS, id]).await,
            Resource::Firewall(_) if found.identity.id == found.identity.immutable => Ok(()),
            Resource::Firewall(_) => client.delete([firewall::PATH, id]).await,
            Resource::Ingress(rule) => return self.change_rule(Method::DELETE, id, *rule).await,
            Resource::RouteTable(table) => self.delete_routes(table).await,
            Resource::IpForwarding(_) => Err(PROVIDER.refuse(id, Refusal::Unsupported("a machine always forwards traffic"))),
        }
        .map(|()| Submission::new(id, None))
    }
}

// --- [NETWORKS]

#[derive(Deserialize)]
struct Single {
    vpc: Vpc,
}

#[derive(Deserialize)]
struct SingleSubnet {
    vpc_subnet: Vpc,
}

#[derive(Deserialize)]
struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    default: Option<bool>,
}

impl Vpc {
    fn network(self) -> Observation<Resource> {
        let network = Network { prefixes: [self.ip_range].into(), account: None, region: Some(self.region.clone()) };
        observed((&self.id, &self.name, Some(&self.region)), true, network.into())
    }

    fn subnet(&self, network: &str, holder: Option<Owner>) -> Observation<Resource> {
        let default = self.default == Some(true);
        let subnet = Subnet { network: network.to_owned(), prefixes: [self.ip_range].into(), location: Some(self.region.clone()), default };
        let found = observed((&self.id, &self.name, Some(&self.region)), true, subnet.into());
        Observation { owner: found.owner.clone().or_else(|| holder.filter(|_| default)), ..found }
    }
}

// --- [PEERINGS]

#[derive(Deserialize)]
struct PeeringAnswer {
    vpc_peering: NativePeering,
}

#[derive(Deserialize)]
struct NativePeering {
    id: String,
    name: String,
    vpc_ids: Vec<String>,
    status: String,
}

impl NativePeering {
    fn observe(self, accepts: bool) -> Observation<Resource> {
        let state = match self.status.as_str() {
            "PROVISIONING" => State::Pending,
            "ACTIVE" => State::Active,
            "DELETING" => State::Deleting,
            _ => State::Other(self.status),
        };
        let (first, second) = self.vpc_ids.into_iter().collect_tuple().unwrap_or_default();
        let (network, remote) = if accepts { (second, first) } else { (first, second) };
        observed((&self.id, &self.name, None), state == State::Active, Peering { network, remote, state }.into())
    }
}

// --- [NAT_GATEWAYS]

#[derive(Deserialize)]
struct GatewayAnswer {
    vpc_nat_gateway: NativeGateway,
}

#[serde_as]
#[derive(Deserialize)]
struct NativeGateway {
    id: String,
    name: String,
    region: String,
    state: String,
    size: Option<NonZero<u64>>,
    #[serde(default)]
    vpcs: BTreeSet<Placement>,
    #[serde(flatten)]
    timeouts: TimeoutSeconds,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    egresses: Egresses,
}

#[serde_as]
#[derive(Default, Deserialize)]
struct Egresses {
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    public_gateways: Vec<PublicGateway>,
}

#[derive(Deserialize)]
struct PublicGateway {
    ip: Option<Ipv4Addr>,
    ipv4: Option<Ipv4Addr>,
}

impl NativeGateway {
    fn observe(self) -> Observation<Resource> {
        let state = match self.state.as_str() {
            "NEW" | "PROVISIONING" => State::Pending,
            "ACTIVE" => State::Active,
            "DELETING" => State::Deleting,
            _ => State::Other(self.state),
        };
        let addresses = self.egresses.public_gateways.into_iter().flat_map(|gateway| gateway.ipv4.into_iter().chain(gateway.ip)).collect();
        let ready = state == State::Active;
        let gateway = NatGateway { state, size: self.size, placements: self.vpcs, addresses, timeouts: self.timeouts };
        observed((&self.id, &self.name, Some(&self.region)), ready, gateway.into())
    }
}

impl Networks {
    async fn put_nat(&self, name: &str, (network, subnet): (&str, &str), spec: &NatSpec, found: Option<&Observation<Resource>>) -> Result<Submission, ProviderError> {
        let client = &self.0.client;
        if let Some((id, gateway)) = found.and_then(|found| Some((&found.identity.id, found.observed.try_as_nat_gateway_ref()?))) {
            let is_placed = gateway.placements.iter().any(|placement| placement.network == network && placement.subnet.as_deref() == Some(subnet)) && spec.addresses.is_subset(&gateway.addresses);
            is_placed.ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the NAT gateway belongs to another subnet or fixed address")))?;
            let name = found.and_then(|found| found.name.as_deref()).unwrap_or(name);
            let body = gateway_body(name, spec.size.or(gateway.size), &gateway.placements, spec.timeouts.or(gateway.timeouts));
            return client.submit(Method::PUT, [NAT_GATEWAYS, id], Some(&body)).await.map(|()| Submission::new(id, None));
        }
        let address = spec.addresses.iter().at_most_one().map_err(|_| PROVIDER.refuse(name, Refusal::Unsupported("a NAT gateway takes one fixed address")))?;
        let size = spec.size.ok_or_else(|| PROVIDER.refuse(name, "a new NAT gateway needs a size"))?;
        let egresses = address.map_or_else(|| json!({}), |ip| json!({ "public_gateways": [{ "ip": ip }] }));
        let placements = BTreeSet::from([Placement { network: network.to_owned(), subnet: Some(subnet.to_owned()), default_gateway: false }]);
        let mut body = gateway_body(name, Some(size), &placements, spec.timeouts);
        body.as_object_mut()
            .into_iter()
            .for_each(|body| body.extend([("region", json!(self.0.location.region)), ("type", json!("PUBLIC")), ("egresses", egresses.clone())].map(|(field, value)| (field.to_owned(), value))));
        client.write::<GatewayAnswer>(Method::POST, [NAT_GATEWAYS], &body).await.map(|created| Submission::new(created.vpc_nat_gateway.id, None))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn gateway_body(name: &str, size: Option<NonZero<u64>>, placements: &BTreeSet<Placement>, timeouts: TimeoutSeconds) -> Value {
    let vpcs = placements.iter().map(|Placement { network, subnet, default_gateway }| json!({ "vpc_uuid": network, "subnet_uuid": subnet, "default_gateway": default_gateway })).collect_vec();
    json!({
        "name": name, "size": size, "vpcs": vpcs,
        "tcp_timeout_seconds": timeouts.tcp, "udp_timeout_seconds": timeouts.udp, "icmp_timeout_seconds": timeouts.icmp
    })
}

fn observed((id, name, region): (&str, &str, Option<&str>), ready: bool, resource: Resource) -> Observation<Resource> {
    let location = Location { region: region.map(str::to_owned), zone: None };
    Observation { name: Some(name.to_owned()), location, ..Observation::new(id, id, named_owner(name), ready, resource) }
}

fn default_range(spec: &NetworkSpec) -> Option<Ipv4Net> {
    let subnets = spec.subnets.keys().copied().filter_map(private_range).min();
    subnets.or_else(|| spec.prefixes.iter().copied().filter_map(private_range).min())
}

fn private_range(range: IpNet) -> Option<Ipv4Net> {
    match range {
        IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(prefix),
        IpNet::V4(_) | IpNet::V6(_) => None,
    }
}
