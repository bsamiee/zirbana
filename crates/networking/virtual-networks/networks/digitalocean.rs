use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team, network_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{CONCURRENT_READS, Discovery, Kind, Location, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier, present};

use super::{Networks, Reach, named, named_owner, uncontended};
use crate::resources::{Connection, NatGateway, Network, Peering, Placement, Segment, State, Subnet, TimeoutSeconds, Translation};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Team {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let is_placed = made(spec).all(|range| private_range(range).is_some()) && (spec.source != Source::Create || default_range(spec).is_some());
        is_placed.ok_or_else(|| {
            let ranges = made(spec).chain(spec.prefixes.iter().copied()).format(", ");
            PROVIDER.refuse(ranges, Refusal::Unsupported("a new network or subnet needs a private IPv4 range between /16 and /28"))
        })?;
        let mut gateways = spec.subnets.iter().filter_map(|(prefix, subnet)| Some((prefix, subnet.nat.as_ref().filter(|nat| nat.source == Source::Create)?)));
        let gateway = gateways.find(|(_, nat)| nat.size.is_none() || nat.addresses.len() > 1);
        gateway.map_or(Ok(()), |(prefix, _)| Err(PROVIDER.refuse(format_args!("the NAT gateway of {prefix}"), Refusal::Invalid("a new one needs a size and takes one fixed address"))))?;
        let route = spec.subnets.values().flat_map(|subnet| subnet.routes.keys()).find(|destination| destination.addr().is_ipv6());
        route.map_or(Ok(()), |destination| Err(PROVIDER.refuse(format_args!("the route to {destination}"), Refusal::Unsupported("a route leads to an IPv4 range"))))
    }

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { Some(self) }

    fn admits(&self) -> Reach { Reach::Nothing }
}

// --- [NETWORKS]

#[derive(Deserialize)]
struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    #[serde(default)]
    default: bool,
}

#[async_trait]
impl Kind<Team> for Network {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpcs", listings: &[("vpcs", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Vpc { id, name, region, ip_range, default } = PROVIDER.decode(native)?;
        Ok(observed(&id, name, Some(region.clone()), true, Self { prefixes: [ip_range].into(), region: Some(region), default, ..Self::default() }))
    }

    async fn create(team: &Team, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpcs"], json!({ "name": named(owner), "region": team.region()?, "ip_range": default_range(spec) })).await
    }

    async fn delete(team: &Team, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        uncontended(is_occupied, || team.erase(<Self as Kind<Team>>::ENDPOINT, found, request)).await?;
        team.client.delete(["tags", &network_tag(&found.identity.id)]).await.map(|()| None).map_err(ProviderError::unconfirmed)
    }
}

fn is_occupied(error: &ProviderError) -> bool {
    match error.status().map(|status| status.as_u16()) {
        Some(403) => error.to_string().contains("with members"),
        status => status == Some(409),
    }
}

#[async_trait]
impl Supplier<Subnet> for Team {
    fn list(&self) -> Discovery<'_, Subnet> {
        let held = Supplier::<Network>::list(self).map_ok(async |network| subnets(self, &network.identity.id).await);
        held.try_buffered(CONCURRENT_READS).map_ok(|subnets| stream::iter(subnets.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn recover(&self, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<Observation<Subnet>>, ProviderError> {
        let is_asked = |found: &Observation<Subnet>| found.is_owned_by(owner) || found.observed.default && found.observed.prefixes.contains(&wanted.prefix);
        let held = subnets(self, wanted.network).await?.into_iter().filter(is_asked);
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

async fn subnets(team: &Team, network: &str) -> Result<Vec<Observation<Subnet>>, ProviderError> {
    let subnet = |Vpc { id, name, region, ip_range, default }: Vpc| {
        let subnet = Subnet { network: network.to_owned(), prefixes: [ip_range].into(), location: Some(region.clone()), default };
        observed(&id, name, Some(region), true, subnet)
    };
    present(team.client.list(["vpcs", network, "subnets"], []).await).map(|held| held.into_iter().flatten().map(subnet).collect())
}

// --- [PEERINGS]

#[derive(Deserialize)]
struct NativePeering {
    id: String,
    name: String,
    vpc_ids: (String, String),
    status: String,
}

#[async_trait]
impl Kind<Team> for Peering {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpc_peerings", listings: &[("vpc_peerings", &[])], tagged_as: None };
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let NativePeering { id, name, vpc_ids: (network, remote), status } = PROVIDER.decode(native)?;
        let (state, failure) = state(status);
        Ok(Observation { failure, ..observed(&id, name, None, state == State::Active, Self { network, remote, state }) })
    }

    async fn recover(team: &Team, &Connection { network, remote, .. }: &Connection<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let connects = |found: &Observation<Self>| [(network, remote), (remote, network)].contains(&(&found.observed.network, &found.observed.remote));
        let found = Supplier::<Self>::list(team).try_collect::<Vec<_>>().await?.into_iter().filter(connects);
        let seen = |held: Self| Self { network: network.to_owned(), remote: remote.to_owned(), ..held };
        Ok(PROVIDER.unique(format_args!("the peering of {network} and {remote}"), found)?.map(|found| found.map(seen)))
    }

    async fn create(team: &Team, Connection { network, remote, .. }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post::<Self>(&["vpc_peerings"], json!({ "name": named(owner), "vpc_ids": [network, remote] })).await
    }

    async fn apply(_: &Team, _: &Observation<Self>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }
}

// --- [NAT_GATEWAYS]

#[derive(Deserialize)]
struct NativeGateway {
    id: String,
    name: String,
    region: String,
    state: String,
    size: Option<NonZero<u64>>,
    vpcs: Option<BTreeSet<Placement>>,
    #[serde(flatten)]
    timeouts: TimeoutSeconds,
    egresses: Option<Egresses>,
}

#[derive(Deserialize)]
struct Egresses {
    public_gateways: Option<Vec<PublicGateway>>,
}

#[serde_as]
#[derive(Deserialize)]
struct PublicGateway {
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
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
        let (state, failure) = state(native.state);
        let addresses = native.egresses.and_then(|egresses| egresses.public_gateways).into_iter().flatten().filter_map(|gateway| gateway.ipv4).collect();
        let gateway = Self { state, size: native.size, placements: native.vpcs.unwrap_or_default(), addresses, timeouts: native.timeouts };
        Ok(Observation { failure, ..observed(&native.id, native.name, Some(native.region), state == State::Active, gateway) })
    }

    async fn create(team: &Team, wanted: Translation<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let placement = Placement { network: wanted.network.to_owned(), subnet: Some(wanted.subnet.to_owned()), default_gateway: false };
        let gateway = Self { state: State::Pending, size: wanted.size, placements: [placement].into(), addresses: wanted.addresses.clone(), timeouts: wanted.timeouts };
        team.post::<Self>(&["vpc_nat_gateways"], settings(Some(&named(owner)), Some(team.region()?), &gateway)).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &Translation<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let held = &found.observed;
        let gateway = Self { size: wanted.size.or(held.size), addresses: BTreeSet::new(), timeouts: wanted.timeouts.or(held.timeouts), ..held.clone() };
        let body = stated(settings(found.name.as_deref(), found.location.region.as_deref(), &gateway));
        team.client.submit(Method::PUT, Self::ENDPOINT.at(&found.identity.id), Some(&body)).await.map(|()| None)
    }
}

fn settings(name: Option<&str>, region: Option<&str>, NatGateway { size, placements, addresses, timeouts, .. }: &NatGateway) -> Value {
    let vpcs = placements.iter().map(|Placement { network, subnet, default_gateway }| json!({ "vpc_uuid": network, "subnet_uuid": subnet, "default_gateway": default_gateway }));
    let egresses = addresses.first().map(|address| json!({ "public_gateways": [{ "ipv4": address }] }));
    json!({
        "name": name,
        "type": "PUBLIC",
        "region": region,
        "size": size,
        "vpcs": vpcs.collect_vec(),
        "egresses": egresses,
        "tcp_timeout_seconds": timeouts.tcp,
        "udp_timeout_seconds": timeouts.udp,
        "icmp_timeout_seconds": timeouts.icmp,
    })
}

// --- [OBSERVATIONS]

fn state(status: String) -> (State, Option<String>) {
    match status.as_str() {
        "NEW" | "PROVISIONING" => (State::Pending, None),
        "ACTIVE" => (State::Active, None),
        "DELETING" => (State::Deleting, None),
        _ => (State::Pending, Some(status)),
    }
}

fn observed<T>(id: &str, name: String, region: Option<String>, ready: bool, resource: T) -> Observation<T> {
    let owner = named_owner(&name);
    Observation { name: Some(name), location: Location { region, zone: None }, ..Observation::new(id, id, owner, ready, resource) }
}

fn made(spec: &NetworkSpec) -> impl Iterator<Item = IpNet> { spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create).map(|(range, _)| *range) }

fn default_range(spec: &NetworkSpec) -> Option<Ipv4Net> { made(spec).chain(spec.prefixes.iter().copied()).find_map(private_range) }

fn private_range(range: IpNet) -> Option<Ipv4Net> {
    match range {
        IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(prefix),
        IpNet::V4(_) | IpNet::V6(_) => None,
    }
}
