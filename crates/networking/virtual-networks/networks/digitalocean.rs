use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Discovery, Kind, Location, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Networks, named, named_owner};
use crate::resources::{Connection, NatGateway, Network, Peering, Placement, Segment, State, Subnet, TimeoutSeconds, Translation};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const DROPLET: &str = "do:droplet:";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Team {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let ranges = spec.subnets.keys().chain(&spec.prefixes);
        let is_usable = default_range(spec).is_some() && spec.subnets.keys().copied().all(|range| private_range(range).is_some());
        is_usable.ok_or_else(|| PROVIDER.refuse(ranges.format(", "), Refusal::Unsupported("a subnet needs a private IPv4 range between /16 and /28")))
    }

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { Some(self) }
}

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
    fn subnet(self, network: &str) -> Observation<Subnet> {
        let subnet = Subnet { network: network.to_owned(), prefixes: [self.ip_range].into(), location: Some(self.region.clone()), default: self.default == Some(true) };
        observed((&self.id, &self.name, Some(&self.region)), true, subnet)
    }
}

#[async_trait]
impl Kind<Team> for Network {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpcs", listings: &[("vpcs", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Vpc { id, name, region, .. } = PROVIDER.decode(native)?;
        Ok(observed((&id, &name, Some(&region)), true, Self { region: Some(region.clone()), ..Self::default() }))
    }

    async fn create(team: &Team, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpcs"], json!({ "name": named(owner), "region": team.region()?, "ip_range": default_range(spec) })).await
    }
}

#[async_trait]
impl Supplier<Subnet> for Team {
    fn list(&self) -> Discovery<'_, Subnet> { vpcs(self).map_ok(|network| subnets(self, network)).try_flatten().boxed() }

    async fn recover(&self, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<Observation<Subnet>>, ProviderError> {
        let is_asked = |found: &Observation<Subnet>| found.is_owned_by(owner) || found.observed.default && found.observed.prefixes.contains(&wanted.prefix);
        let held = subnets(self, wanted.network.to_owned()).try_collect::<Vec<_>>().await?.into_iter().filter(is_asked);
        Ok(PROVIDER.unique(owner, held)?.map(|found| Observation { owner: Some(Owner::Request(owner)), ..found }))
    }

    async fn create(&self, wanted: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": named(owner), "ip_range": wanted.prefix });
        self.client.write::<Answer<Vpc>>(Method::POST, ["vpcs", wanted.network, "subnets"], &body).await.map(|created| Submission::new(created.item.id, None))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Subnet>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id]).await.map(|()| None)
    }
}

fn vpcs(team: &Team) -> BoxStream<'_, Result<String, ProviderError>> { team.client.rows::<Vpc>(["vpcs"], []).map_ok(|vpc| vpc.id).boxed() }

fn subnets(team: &Team, network: String) -> Discovery<'_, Subnet> { team.client.rows::<Vpc>(["vpcs", &network, "subnets"], []).map_ok(move |native| native.subnet(&network)).boxed() }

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
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpc_peerings", listings: &[("vpc_peerings", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let NativePeering { id, name, vpc_ids, status } = PROVIDER.decode(native)?;
        let (network, remote) = vpc_ids.into_iter().collect_tuple().unwrap_or_default();
        let state = state(status);
        Ok(observed((&id, &name, None), state == State::Active, Self { network, remote, state }))
    }

    async fn recover(team: &Team, &Connection { network, remote, accepts, .. }: &Connection<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let connects = |found: &Observation<Self>| [(network, remote), (remote, network)].contains(&(&found.observed.network, &found.observed.remote));
        let found = Supplier::<Self>::list(team).try_collect::<Vec<_>>().await?.into_iter().filter(connects);
        let turned = |held: Self| if accepts { Self { network: held.remote, remote: held.network, state: held.state } } else { held };
        Ok(PROVIDER.unique(format_args!("the peering of {network} and {remote}"), found)?.map(|found| found.map(turned)))
    }

    async fn create(team: &Team, Connection { network, remote, .. }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpc_peerings"], json!({ "name": named(owner), "vpc_ids": [network, remote] })).await
    }

    async fn apply(_: &Team, _: &Observation<Self>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }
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
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpc_nat_gateways", listings: &[("vpc_nat_gateways", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Mark;
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let native = PROVIDER.decode::<NativeGateway>(native)?;
        let addresses = native.egresses.public_gateways.into_iter().flat_map(|gateway| gateway.ipv4.into_iter().chain(gateway.ip)).collect();
        let state = state(native.state);
        let ready = state == State::Active;
        let gateway = Self { state, size: native.size, placements: native.vpcs, addresses, timeouts: native.timeouts };
        Ok(observed((&native.id, &native.name, Some(&native.region)), ready, gateway))
    }

    async fn create(team: &Team, wanted: Translation<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = named(owner);
        let address = wanted.addresses.iter().at_most_one().map_err(|_| PROVIDER.refuse(&name, Refusal::Unsupported("a NAT gateway takes one fixed address")))?;
        let size = wanted.size.ok_or_else(|| PROVIDER.refuse(&name, "a new NAT gateway needs a size"))?;
        let placement = Placement { network: wanted.network.to_owned(), subnet: Some(wanted.subnet.to_owned()), default_gateway: false };
        let settings = settings(&name, size, [&placement], wanted.timeouts);
        let creation = json!({ "region": team.region()?, "type": "PUBLIC", "egresses": { "public_gateways": address.map(|ip| [json!({ "ip": ip })]) } });
        let body = [settings, creation].into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
        team.post::<Self>(&["vpc_nat_gateways"], body.flatten().collect()).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &Translation<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, held) = (&found.identity.id, &found.observed);
        let size = wanted.size.or(held.size).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let body = settings(found.name.as_deref().unwrap_or_default(), size, &held.placements, wanted.timeouts.or(held.timeouts));
        team.client.submit(Method::PUT, Self::ENDPOINT.at(id), Some(&body)).await.map(|()| None)
    }
}

fn settings<'placement>(name: &str, size: NonZero<u64>, placements: impl IntoIterator<Item = &'placement Placement>, TimeoutSeconds { tcp, udp, icmp }: TimeoutSeconds) -> Value {
    let vpcs = placements.into_iter().map(|Placement { network, subnet, default_gateway }| json!({ "vpc_uuid": network, "subnet_uuid": subnet, "default_gateway": default_gateway }));
    stated(json!({ "name": name, "size": size, "vpcs": vpcs.collect_vec(), "tcp_timeout_seconds": tcp, "udp_timeout_seconds": udp, "icmp_timeout_seconds": icmp }))
}

// --- [OBSERVATIONS]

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
