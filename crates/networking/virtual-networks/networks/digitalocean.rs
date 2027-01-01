use core::future::ready;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, PROVIDER, Team, network_tag};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Identity, Kind, Location, Mutations, Natives, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Scope, Submission, Supplier,
    present, uncontended,
};

use super::{NAME, Networks, named};
use crate::resources::{ExplicitRoutes, FirewallEffects, Integrity, Network, NetworkCapabilities, NetworkRanges, NextHop, Occupant, Peering, PeeringRequest, Reach, Subnet, SubnetRequest};
use crate::topology::{NetworkSpec, Origin, Part};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const UNPLACED: Refusal = Refusal::Unsupported("a new network or subnet needs a private IPv4 range between /16 and /28, outside 10.229/16, 10.244/15 and 10.246.0/24");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Vpc {
    id: String,
    name: String,
    region: String,
    ip_range: IpNet,
    #[serde(default)]
    default: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NativePeering {
    id: String,
    name: String,
    vpc_ids: (String, String),
    status: Status,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Status {
    New,
    Provisioning,
    Active,
    Deleting,
    #[serde(untagged)]
    Other(String),
}

impl From<Status> for Condition {
    fn from(status: Status) -> Self {
        match status {
            Status::New | Status::Provisioning => Self::Pending,
            Status::Active => Self::Ready,
            Status::Deleting => Self::Leaving,
            Status::Other(status) => Self::Failed(status),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Team {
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

    fn refusals(&self, spec: &NetworkSpec) -> Vec<(Part, Refusal)> {
        let (is_new, first) = (spec.origin == Origin::Create, default_range(spec));
        let subnets = spec.subnets.iter().flat_map(|(&range, subnet)| {
            let is_small = is_new && subnet.origin == Origin::Create && range.prefix_len() > 24 && Some(range) != first;
            let is_numbered = subnet.routes.keys().any(|to| to.addr().is_ipv6());
            let is_unsized = subnet.nat.as_ref().is_some_and(|nat| nat.origin == Origin::Create && (nat.size.is_none() || nat.addresses.len() > 1));
            [
                is_small.then_some((Part::Subnet(range), Refusal::Unsupported("each subnet beside the first one of a new network needs a range between /16 and /24"))),
                is_numbered.then_some((Part::RouteTable(range), Refusal::Unsupported("a route leads to an IPv4 range"))),
                is_unsized.then_some((Part::NatGateway(range), Refusal::Invalid("a new one needs a size and takes one fixed address"))),
            ]
        });
        subnets.chain([(is_new && first.is_none()).then_some((Part::Network, UNPLACED))]).flatten().collect()
    }
}

fn observed<T>(id: &str, name: String, region: Option<String>, condition: Condition, resource: T) -> Observation<T> {
    let owner = Owner::named(NAME, &name);
    Observation { name: Some(name), location: Location { region, zone: None }, ..Observation::new(id, id, owner, condition, resource) }
}

fn next_hop_from_urn(urn: &str) -> Option<NextHop> {
    match urn.rsplit_once(':')? {
        ("do:droplet", machine) => Some(NextHop::Machine(machine.to_owned())),
        ("do:nat_gateway", gateway) => Some(NextHop::NatGateway(gateway.to_owned())),
        _ => None,
    }
}

// --- [NETWORKS]

impl Kind<Team> for Network {
    type Native = Vpc;

    const ENDPOINT: Endpoint = Endpoint { collections: &["vpcs"], .. };

    fn guarantees() -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn capabilities() -> NetworkCapabilities {
        let (ranges, explicit_routes) = (NetworkRanges::Single, ExplicitRoutes::NatGateways);
        NetworkCapabilities { ranges, explicit_routes, exempts_next_hops: true, admits: Reach::Nothing, firewall: FirewallEffects { denies_unlisted: true, .. }, separates_parts: true, .. }
    }

    fn observe(_: &Team, Vpc { id, name, region, ip_range, default }: Vpc, (): &()) -> Result<Observation<Self>, ProviderError> {
        Ok(observed(&id, name, Some(region.clone()), Condition::Ready, Self { prefixes: [ip_range].into(), region: Some(region), default, ..Self::default() }))
    }

    async fn create(team: &Team, spec: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["vpcs"], json!({ "name": named(owner), "region": team.region()?, "ip_range": default_range(spec) })).await
    }

    async fn delete(team: &Team, found: &Observation<Self>, request: Uuid) -> Result<Operation, ProviderError> {
        let tag = network_tag(&found.identity.id);
        let erase = uncontended(team.limits(), zirbana_accounts::Status::Conflict, || Natives::<Vpc>::erase(team, <Self as Kind<Team>>::ENDPOINT, found, request));
        Mutations::new().then([erase]).then([team.client.delete(["tags", &tag])]).await
    }
}

#[async_trait]
impl Supplier<Subnet> for Team {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Subnet> {
        let held = Supplier::<Network>::list(self).map_ok(async |network| subnets(self, &network.identity.id).await);
        held.try_buffered(self.limits().concurrency.get()).map_ok(|subnets| stream::iter(subnets.into_iter().map(Ok))).try_flatten().boxed()
    }

    fn check(&self, wanted: &SubnetRequest<'_>) -> Result<(), ProviderError> { is_private(&wanted.prefix).ok_or_else(|| PROVIDER.refuse(wanted.prefix, UNPLACED)) }

    async fn find_order(&self, wanted: &SubnetRequest<'_>, owner: Uuid) -> Result<Option<Observation<Subnet>>, ProviderError> {
        let is_asked = |found: &Observation<Subnet>| found.is_owned_by(owner) || found.observed.default && found.observed.prefixes.contains(&wanted.prefix);
        let held = subnets(self, wanted.network).await?.into_iter().filter(is_asked);
        PROVIDER.unique(owner, held)
    }

    async fn create(&self, wanted: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": named(owner), "ip_range": wanted.prefix });
        self.client.write::<Vpc>(Method::POST, ["vpcs", wanted.network, "subnets"], &body).await.map(|created| Submission::new(created.id, ()))
    }

    async fn delete(&self, found: &Observation<Subnet>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(["vpcs", &found.observed.network, "subnets", &found.identity.id]).await }
}

async fn subnets(team: &Team, network: &str) -> Result<Vec<Observation<Subnet>>, ProviderError> {
    let subnet = |Vpc { id, name, region, ip_range, default }: Vpc| {
        let subnet = Subnet { network: network.to_owned(), prefixes: [ip_range].into(), ipv6: None, location: Some(region.clone()), default };
        observed(&id, name, Some(region), Condition::Ready, subnet)
    };
    present(team.client.list(["vpcs", network, "subnets"], []).await).map(|held| held.into_iter().flatten().map(subnet).collect())
}

fn default_range(spec: &NetworkSpec) -> Option<IpNet> {
    let made = spec.subnets.iter().filter(|(_, subnet)| subnet.origin == Origin::Create).map(|(range, _)| range);
    made.chain(&spec.prefixes).copied().find(is_private)
}

fn is_private(range: &IpNet) -> bool {
    let is_reserved = |prefix: &Ipv4Net| matches!(prefix.network().octets(), [10, 229 | 244 | 245, ..] | [10, 246, 0, _]);
    matches!(range, IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() && !is_reserved(prefix))
}

// --- [PEERINGS]

impl Kind<Team> for Peering {
    type Native = NativePeering;

    const ENDPOINT: Endpoint = Endpoint { collections: &["vpc_peerings"], .. };

    fn guarantees() -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn observe(_: &Team, NativePeering { id, name, vpc_ids: (network, remote), status }: NativePeering, (): &()) -> Result<Observation<Self>, ProviderError> {
        Ok(observed(&id, name, None, status.into(), Self { network, remote, integrity: Integrity::Intact }))
    }

    async fn find_order(team: &Team, &PeeringRequest { network, remote, .. }: &Self::Request<'_>, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let connects = |found: &Observation<Self>| ready([(network, remote), (remote, network)].contains(&(&found.observed.network, &found.observed.remote)));
        let found = Supplier::<Self>::list(team).try_filter(connects).try_collect::<Vec<_>>().await?;
        let seen = |held: Self| Self { network: network.to_owned(), remote: remote.to_owned(), ..held };
        Ok(PROVIDER.unique(format_args!("the peering of {network} and {remote}"), found)?.map(|found| found.map(seen)))
    }

    async fn create(team: &Team, PeeringRequest { network, remote, .. }: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        team.post(&["vpc_peerings"], json!({ "name": named(owner), "vpc_ids": [network, remote] })).await
    }
}
