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
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Submission, Supplier};

use super::{Capability, Desired, NAME, Networks, Request, UNSUPPORTED, erase, found, named_owner, put, resources};
use crate::resources::{IpForwarding, NatGateway, Network, NextHop, Peering, Placement, Resource, State, Subnet, TimeoutSeconds};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const DROPLET: &str = "do:droplet:";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[derive(Deserialize)]
struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    default: Option<bool>,
}

impl Vpc {
    fn network(&self) -> Observation<Network> {
        let network = Network { prefixes: [self.ip_range].into(), account: None, region: Some(self.region.clone()) };
        observed((&self.id, &self.name, Some(&self.region)), true, network)
    }

    fn subnet(&self, network: &str, holder: Option<Owner>) -> Observation<Resource> {
        let default = self.default == Some(true);
        let subnet = Subnet { network: network.to_owned(), prefixes: [self.ip_range].into(), location: Some(self.region.clone()), default };
        let found = observed((&self.id, &self.name, Some(&self.region)), true, Resource::from(subnet));
        Observation { owner: found.owner.clone().or_else(|| holder.filter(|_| default)), ..found }
    }
}

// --- [PEERINGS]

#[derive(Deserialize)]
struct NativePeering {
    id: String,
    name: String,
    vpc_ids: Vec<String>,
    status: String,
}

#[async_trait]
impl Kind<Team> for Peering {
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["vpc_peerings"], listings: &[("vpc_peerings", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let NativePeering { id, name, vpc_ids, status } = PROVIDER.decode(native)?;
        let (network, remote) = vpc_ids.into_iter().collect_tuple().unwrap_or_default();
        let state = state(status);
        Ok(Some(observed((&id, &name, None), state == State::Active, Self { network, remote, state })))
    }

    async fn create(team: &Team, wanted: &Self, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpc_peerings"], json!({ "name": Lookup::Owner(owner).name(NAME), "vpc_ids": [wanted.network, wanted.remote] })).await
    }
}

// --- [NAT_GATEWAYS]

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

#[async_trait]
impl Kind<Team> for NatGateway {
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["vpc_nat_gateways"], listings: &[("vpc_nat_gateways", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let native = PROVIDER.decode::<NativeGateway>(native)?;
        let addresses = native.egresses.public_gateways.into_iter().flat_map(|gateway| gateway.ipv4.into_iter().chain(gateway.ip)).collect();
        let state = state(native.state);
        let ready = state == State::Active;
        let gateway = Self { state, size: native.size, placements: native.vpcs, addresses, timeouts: native.timeouts };
        Ok(Some(observed((&native.id, &native.name, Some(&native.region)), ready, gateway)))
    }

    async fn create(team: &Team, wanted: &Self, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Lookup::Owner(owner).name(NAME);
        let address = wanted.addresses.iter().at_most_one().map_err(|_| PROVIDER.refuse(&*name, Refusal::Unsupported("a NAT gateway takes one fixed address")))?;
        wanted.size.ok_or_else(|| PROVIDER.refuse(&*name, "a new NAT gateway needs a size"))?;
        let egresses = json!({ "public_gateways": address.map(|ip| [json!({ "ip": ip })]) });
        team.post::<Self>(&["vpc_nat_gateways"], gateway_body(&name, wanted, json!({ "region": team.region()?, "type": "PUBLIC", "egresses": egresses }))).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &&Self, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let held = &found.observed;
        let changed = Self { size: wanted.size.or(held.size), timeouts: wanted.timeouts.or(held.timeouts), ..held.clone() };
        let body = gateway_body(found.name.as_deref().unwrap_or_default(), &changed, json!({}));
        team.client.submit(Method::PUT, Team::path::<Self>(&found.identity.id)?, Some(&body)).await.map(|()| None)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Team {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::HoldsNat | Capability::SubnetsHoldRanges) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let ranges = spec.subnets.keys().chain(&spec.prefixes);
        let is_usable = default_range(spec).is_some() && spec.subnets.keys().copied().all(|range| private_range(range).is_some());
        is_usable.ok_or_else(|| PROVIDER.refuse(ranges.format(", "), Refusal::Unsupported("a subnet needs a private IPv4 range between /16 and /28")))
    }

    fn list(&self) -> Discovery<'_, Resource> {
        let networks = self.client.rows::<Vpc>(["vpcs"], []).and_then(async |vpc| {
            let listed = subnets(self, &vpc.id).await?;
            let routes = join_all(listed.iter().map(|subnet| routes::list(self, &vpc.id, &subnet.id))).await;
            let tables = iter::zip(&listed, routes).map(|(subnet, routes)| Ok(routes::table(&vpc.id, &subnet.id, None, routes?)));
            let subnets = listed.iter().map(|subnet| Ok(subnet.subnet(&vpc.id, None)));
            Ok(stream::iter(iter::once(Ok(vpc.network().map(Resource::from))).chain(subnets).chain(tables).collect_vec()))
        });
        let firewalls = stream::once(firewall::list(self)).map_ok(|found| stream::iter(found.into_iter().map(|native| Ok(native.observe())))).try_flatten();
        stream::select_all([networks.try_flatten().boxed(), firewalls.boxed(), resources(Supplier::<NatGateway>::list(self)), resources(Supplier::<Peering>::list(self))]).boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let (lookup, network) = (request.lookup(), request.network_id());
        match &request.desired {
            Desired::Network(_) => found::<Network>(self, lookup).await,
            Desired::NatGateway(_) => found::<NatGateway>(self, lookup).await,
            Desired::Subnet(wanted) => {
                let is_asked = |subnet: &Vpc| match lookup {
                    Lookup::Id(id) => subnet.id == id,
                    Lookup::Owner(owner) => named_owner(&subnet.name) == Some(Owner::Request(owner)) || subnet.default == Some(true) && wanted.prefixes.contains(&subnet.ip_range),
                };
                let asked = PROVIDER.unique(lookup, subnets(self, network).await?.into_iter().filter(is_asked))?;
                Ok(asked.map(|native| native.subnet(network, Some(Owner::Request(request.owner)))))
            }
            Desired::Peering { remote, accepts, .. } => {
                let connects = |Peering { network: first, remote: second, .. }: &Peering| [(network, *remote), (*remote, network)].contains(&(first, second));
                let peerings = Supplier::<Peering>::list(self).try_collect::<Vec<_>>().await?.into_iter().filter(|found| connects(&found.observed));
                let turned =
                    |Peering { network: first, remote: second, state }| if *accepts { Peering { network: second, remote: first, state } } else { Peering { network: first, remote: second, state } };
                Ok(PROVIDER.unique(lookup, peerings)?.map(|found| found.map(|peering| turned(peering).into())))
            }
            Desired::Firewall { .. } => firewall::read(self, network, request.owner).await.map(Some),
            Desired::IpForwarding { machine, .. } => {
                let id = &machine.identity.id;
                let forwarding = IpForwarding { network: network.to_owned(), enabled: true, next_hops: BTreeSet::from([NextHop::Machine(id.clone())]) };
                Ok(Some(Observation::new(id, &machine.identity.immutable, None, true, forwarding.into())))
            }
            Desired::RouteTable { subnet, .. } => Ok(Some(routes::table(network, subnet, Some(request.owner), routes::list(self, network, subnet).await?))),
            Desired::Ingress { .. } => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, held: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let (network, run) = (request.network_id(), (request.owner, attempt));
        match &request.desired {
            Desired::Network(spec) => put::<Network>(self, run, held, spec, spec).await,
            Desired::NatGateway(wanted) => put::<NatGateway>(self, run, held, wanted, &wanted).await,
            Desired::Subnet(wanted) => {
                let body = json!({ "name": request.lookup().name(NAME), "ip_range": wanted.prefixes.first() });
                let created = self.client.write::<Answer<Vpc>>(Method::POST, ["vpcs", network, "subnets"], &body).await?;
                Ok(Submission::new(created.item.id, None))
            }
            Desired::Peering { remote, accepts: false, .. } if held.is_none() => {
                let wanted = Peering { network: network.to_owned(), remote: (*remote).to_owned(), state: State::Pending };
                put::<Peering>(self, run, None, &wanted, &()).await
            }
            Desired::Peering { .. } => Ok(Submission { id: None, operation: None }),
            Desired::Firewall { .. } => firewall::put(self, network, request.owner).await,
            Desired::Ingress { firewall, rule } => firewall::change_rule(self, Method::POST, firewall, *rule).await,
            Desired::RouteTable { subnet, routes, .. } => routes::put(self, (network, subnet), routes, held).await,
            Desired::IpForwarding { .. } => Err(PROVIDER.refuse(request.lookup(), UNSUPPORTED)),
        }
    }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = found.identity.id.as_str();
        match &found.observed {
            Resource::Network(network) => return erase(self, found, network, attempt).await,
            Resource::NatGateway(gateway) => return erase(self, found, gateway, attempt).await,
            Resource::Peering(peering) => return erase(self, found, peering, attempt).await,
            Resource::Subnet(subnet) => self.client.delete(["vpcs", &subnet.network, "subnets", id]).await,
            Resource::Firewall(_) if found.identity.id == found.identity.immutable => Ok(()),
            Resource::Firewall(_) => self.client.delete([firewall::PATH, id]).await,
            Resource::Ingress(rule) => return firewall::change_rule(self, Method::DELETE, id, *rule).await,
            Resource::RouteTable(table) => routes::delete(self, table).await,
            Resource::IpForwarding(_) => Err(PROVIDER.refuse(id, UNSUPPORTED)),
        }
        .map(|()| Submission::new(id, None))
    }

    async fn progress(&self, operation: &Operation) -> Result<Progress, ProviderError> { firewall::progress(self, operation).await }
}

#[async_trait]
impl Kind<Team> for Network {
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["vpcs"], listings: &[("vpcs", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> { Ok(Some(PROVIDER.decode::<Vpc>(native)?.network())) }

    async fn create(team: &Team, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpcs"], json!({ "name": Lookup::Owner(owner).name(NAME), "region": team.region()?, "ip_range": default_range(spec) })).await
    }
}

async fn subnets(account: &Team, network: &str) -> Result<Vec<Vpc>, ProviderError> { account.client.list(["vpcs", network, "subnets"], []).await }

fn gateway_body(name: &str, NatGateway { size, placements, timeouts, .. }: &NatGateway, creation: Value) -> Value {
    let vpcs = placements.iter().map(|Placement { network, subnet, default_gateway }| json!({ "vpc_uuid": network, "subnet_uuid": subnet, "default_gateway": default_gateway })).collect_vec();
    let settings = json!({
        "name": name, "size": size, "vpcs": vpcs,
        "tcp_timeout_seconds": timeouts.tcp, "udp_timeout_seconds": timeouts.udp, "icmp_timeout_seconds": timeouts.icmp
    });
    [settings, creation].into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None }).flatten().collect()
}

fn state(status: String) -> State {
    match status.as_str() {
        "NEW" | "PROVISIONING" => State::Pending,
        "ACTIVE" => State::Active,
        "DELETING" => State::Deleting,
        _ => State::Other(status),
    }
}

fn observed<T>((id, name, region): (&str, &str, Option<&str>), ready: bool, resource: T) -> Observation<T> {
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
