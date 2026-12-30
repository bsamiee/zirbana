use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Endpoint, Team, network_tag};
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Identity, Kind, Location, MutationBatch, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier,
    present, uncontended,
};

use super::{Claim, NAME, Networks, named};
use crate::resources::{
    ExplicitRoutes, FirewallEffects, Network, NetworkCapabilities, NetworkRanges, NextHop, Occupant, Peering, PeeringRequest, Ports, Protocol, Reach, State, Subnet, SubnetRequest,
};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    #[serde(default)]
    default: bool,
}

#[derive(Deserialize)]
struct NativePeering {
    id: String,
    name: String,
    vpc_ids: (String, String),
    status: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Team {
    fn fault(&self, spec: &NetworkSpec, claim: Claim<'_>) -> Option<Refusal> {
        let unplaced = Refusal::Unsupported("a new network or subnet needs a private IPv4 range between /16 and /28");
        Some(match claim {
            Claim::Network(_) if default_range(spec).is_none() => unplaced,
            Claim::Subnet(range, _) if !is_private(&range) => unplaced,
            Claim::NatGateway(_, nat) if nat.source == Source::Create && (nat.size.is_none() || nat.addresses.len() > 1) => Refusal::Invalid("a new one needs a size and takes one fixed address"),
            Claim::Route { destination, .. } if destination.addr().is_ipv6() => Refusal::Unsupported("a route leads to an IPv4 range"),
            Claim::Ingress(rule) if matches!(rule.protocol, Protocol::Tcp(ports) | Protocol::Udp(ports) if ports == Ports::from(0)) =>
                Refusal::Unsupported("DigitalOcean uses port zero to select all ports"),
            _ => return None,
        })
    }

    async fn occupants(&self, network: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        #[derive(Deserialize)]
        struct Member {
            urn: String,
        }

        let members = present(self.client.list::<Member>(["vpcs", network, "subnets", subnet, "members"], []).await)?;
        let occupant = |Member { urn }| match next_hop_from_urn(&urn) {
            Some(NextHop::Machine(id)) => Occupant::Machine(Identity { id: id.clone(), immutable: id }),
            Some(NextHop::NatGateway(id)) => Occupant::NatGateway(id),
            _ => Occupant::Other(urn),
        };
        Ok(members.into_iter().flatten().map(occupant).collect())
    }
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Team> for Network {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpcs", listings: &[("vpcs", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn capabilities() -> NetworkCapabilities {
        let firewall = FirewallEffects { denies_unlisted: true, .. };
        NetworkCapabilities { ranges: NetworkRanges::Single, explicit_routes: ExplicitRoutes::NatGateways, exempts_next_hops: true, admits: Reach::Nothing, firewall, .. }
    }

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Vpc { id, name, region, ip_range, default } = PROVIDER.decode(native)?;
        Ok(observed(&id, name, Some(region.clone()), true, Self { prefixes: [ip_range].into(), region: Some(region), default, ..Self::default() }))
    }

    async fn create(team: &Team, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["vpcs"], json!({ "name": named(owner), "region": team.region()?, "ip_range": default_range(spec) })).await
    }

    async fn delete(team: &Team, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let erase = uncontended(team.limits(), is_occupied, || team.erase(<Self as Kind<Team>>::ENDPOINT, found, request));
        let untag = async { present(team.client.delete(["tags", &network_tag(&found.identity.id)]).await).map(|_| None) };
        MutationBatch::default().then([erase]).await?.then([untag]).await.map(|sent| sent.operation)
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
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Subnet> {
        let held = Supplier::<Network>::list(self).map_ok(async |network| subnets(self, &network.identity.id).await);
        held.try_buffered(self.limits().concurrency.get()).map_ok(|subnets| stream::iter(subnets.into_iter().map(Ok))).try_flatten().boxed()
    }

    async fn find_order(&self, wanted: &SubnetRequest<'_>, owner: Uuid) -> Result<Option<Observation<Subnet>>, ProviderError> {
        let is_asked = |found: &Observation<Subnet>| found.is_owned_by(owner) || found.observed.default && found.observed.prefixes.contains(&wanted.prefix);
        let held = subnets(self, wanted.network).await?.into_iter().filter(is_asked);
        PROVIDER.unique(owner, held)
    }

    async fn create(&self, wanted: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": named(owner), "ip_range": wanted.prefix });
        self.client.write::<Answer<Vpc>>(Method::POST, ["vpcs", wanted.network, "subnets"], &body).await.map(|created| Submission::new(created.item.id, None))
    }

    async fn delete(&self, found: &Observation<Subnet>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id]).await.map(|()| None)
    }
}

async fn subnets(team: &Team, network: &str) -> Result<Vec<Observation<Subnet>>, ProviderError> {
    let subnet = |Vpc { id, name, region, ip_range, default }: Vpc| {
        let subnet = Subnet { network: network.to_owned(), prefixes: [ip_range].into(), ipv6: None, location: Some(region.clone()), default };
        observed(&id, name, Some(region), true, subnet)
    };
    present(team.client.list(["vpcs", network, "subnets"], []).await).map(|held| held.into_iter().flatten().map(subnet).collect())
}

// --- [PEERINGS]

#[async_trait]
impl Kind<Team> for Peering {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpc_peerings", listings: &[("vpc_peerings", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let NativePeering { id, name, vpc_ids: (network, remote), status } = PROVIDER.decode(native)?;
        let (state, failure) = state(status);
        Ok(Observation { failure, ..observed(&id, name, None, state == State::Active, Self { network, remote, state }) })
    }

    async fn find_order(team: &Team, &PeeringRequest { network, remote, .. }: &PeeringRequest<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let connects = |found: &Observation<Self>| [(network, remote), (remote, network)].contains(&(&found.observed.network, &found.observed.remote));
        let found = Supplier::<Self>::list(team).try_collect::<Vec<_>>().await?.into_iter().filter(connects);
        let seen = |held: Self| Self { network: network.to_owned(), remote: remote.to_owned(), ..held };
        Ok(PROVIDER.unique(format_args!("the peering of {network} and {remote}"), found)?.map(|found| found.map(seen)))
    }

    async fn create(team: &Team, PeeringRequest { network, remote, .. }: PeeringRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["vpc_peerings"], json!({ "name": named(owner), "vpc_ids": [network, remote] })).await
    }

    async fn apply(_: &Team, _: &Observation<Self>, _: &PeeringRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }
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
    let owner = Owner::named(NAME, &name);
    Observation { name: Some(name), location: Location { region, zone: None }, ..Observation::new(id, id, owner, ready, resource) }
}

fn next_hop_from_urn(urn: &str) -> Option<NextHop> {
    match urn.rsplit_once(':')? {
        ("do:droplet", machine) => Some(NextHop::Machine(machine.to_owned())),
        ("do:nat_gateway", gateway) => Some(NextHop::NatGateway(gateway.to_owned())),
        _ => None,
    }
}

fn default_range(spec: &NetworkSpec) -> Option<IpNet> {
    let made = spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create).map(|(range, _)| range);
    made.chain(&spec.prefixes).copied().find(is_private)
}

fn is_private(range: &IpNet) -> bool { matches!(range, IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private()) }
