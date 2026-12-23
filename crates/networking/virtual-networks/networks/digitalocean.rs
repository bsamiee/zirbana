use core::any::Any;
use core::fmt;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use self::routes::SubnetRoutes;
use super::{Lookup, Network, NetworkProvider, NetworkSpec, Outcome, SubnetSpec};
use crate::nat_gateways::{NatGateway, NatGatewayProvider, NatGateways, NatSpec, NatState, Placement, TimeoutSeconds};
use crate::peerings::{Pair, PeeringProvider};
use crate::routes::RouteProvider;

// --- [MODULES] -------------------------------------------------------------------------

mod internet_access;
mod peerings;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const DROPLET: &str = "do:droplet:";

const SUBNET_RANGE: &str = "a subnet beside the default one needs a private IPv4 range between /16 and /24";

const NAT_PATH: &str = "vpc_nat_gateways";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub region: String,
}

#[async_trait(?Send)]
impl NetworkProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool { !network.prefixes.is_empty() && network.prefixes.iter().all(|prefix| spec.prefixes.iter().any(|range| range.contains(prefix))) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let default = IpNet::from(default_prefix(spec)?);
        let is_usable = spec.subnets.iter().filter(|range| **range != default).all(is_subnet);
        is_usable.ok_or_else(|| refused(spec.subnets.iter().format(", "), SUBNET_RANGE))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.firewall_progress(operation).await }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpcs: Vec<Vpc>,
        }

        let found = match lookup {
            Lookup::Id(id) => self.client.find::<Single>(["vpcs", id]).await?.map(|answer| answer.vpc),
            Lookup::Owner(owner) => {
                let found = unique(owner, self.client.list(["vpcs"], [], |page: Listing| page.vpcs).await?.into_iter().filter(|vpc| vpc.name == owner))?;
                let is_foreign = found.as_ref().is_some_and(|vpc| vpc.description.as_deref().and_then(|text| text.lines().next()) != Some(owner));
                (!is_foreign).then_some(found).ok_or_else(|| refused(owner, "the network with the matching name has another owner"))?
            }
        };
        found.map(|vpc| self.network(vpc)).transpose()
    }

    async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = json!({ "name": owner, "description": format!("{owner}\n{request}"), "region": self.region, "ip_range": default_prefix(spec)? });
        let created: Single = self.client.write(Method::POST, ["vpcs"], &body).await?;
        self.network(created.vpc).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    async fn delete(&self, network: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["vpcs", &network.id]).await.map(|()| None) }

    fn is_default_subnet(&self, spec: &SubnetSpec<'_>) -> bool { spec.parent.prefixes.contains(&spec.prefix) }

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_subnets: Vec<Vpc>,
        }

        let path = ["vpcs", spec.parent.id.as_str(), "subnets"];
        let found = match lookup {
            Lookup::Id(id) => self.client.find::<SingleSubnet>(path.into_iter().chain([id])).await?.map(|answer| answer.vpc_subnet),
            Lookup::Owner(owner) => {
                let is_default = self.is_default_subnet(spec);
                let is_owned = |subnet: &Vpc| {
                    if is_default {
                        subnet.ip_range == spec.prefix && subnet.default != Some(false)
                    } else {
                        subnet.name.strip_prefix(owner).and_then(|name| name.strip_prefix('-')).is_some_and(is_request)
                    }
                };
                unique(owner, self.client.list(path, [], |page: Listing| page.vpc_subnets).await?.into_iter().filter(is_owned))?
            }
        };
        found.map(|subnet| self.network(subnet)).transpose()
    }

    async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        (!self.is_default_subnet(spec) && is_subnet(&spec.prefix)).ok_or_else(|| refused(owner, SUBNET_RANGE))?;
        let body = json!({ "name": format!("{owner}-{:.20}", request.simple().to_string()), "ip_range": spec.prefix });
        let created: SingleSubnet = self.client.write(Method::POST, ["vpcs", &spec.parent.id, "subnets"], &body).await?;
        self.network(created.vpc_subnet).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(["vpcs", &spec.parent.id, "subnets", &subnet.id]).await.map(|()| None)
    }

    fn nat_gateways(&self) -> Option<NatGateways> { Some(self.clone().into()) }

    fn routes(&self, network: &Network, subnet: &Network, _: &str) -> Arc<dyn RouteProvider> {
        Arc::new(SubnetRoutes { networks: self.clone(), network: network.id.clone(), subnet: subnet.id.clone() })
    }

    fn peering(&self, name: &str, local: &Network, remote: (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> { Pair::of(name, (self, local), remote) }
}

impl Networks {
    fn network(&self, found: Vpc) -> Result<Network, ProviderError> {
        (found.region == self.region).ok_or_else(|| refused(&found.id, "the resource belongs to another region"))?;
        Ok(Network { id: found.id.clone(), identity: found.id, revision: None, prefixes: [found.ip_range].into(), ready: true })
    }
}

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
    description: Option<String>,
    default: Option<bool>,
}

// --- [NAT_GATEWAYS]

#[async_trait(?Send)]
impl NatGatewayProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<NatGateway>, ProviderError> {
        #[derive(Deserialize)]
        struct NatListing {
            vpc_nat_gateways: Vec<NatResource>,
        }
        let found = match lookup {
            Lookup::Id(id) => self.client.find::<NatAnswer>([NAT_PATH, id]).await?.map(|answer| answer.vpc_nat_gateway),
            Lookup::Owner(owner) => {
                let listed = self.client.list([NAT_PATH], [], |page: NatListing| page.vpc_nat_gateways).await?;
                unique(owner, listed.into_iter().filter(|gateway| gateway.name == owner))?
            }
        };
        found.as_ref().is_none_or(|gateway| gateway.region == self.region).ok_or_else(|| refused(lookup.subject(), "the NAT gateway belongs to another region"))?;
        Ok(found.map(NatGateway::from))
    }

    async fn create(&self, spec: &NatSpec) -> Result<NatGateway, ProviderError> {
        let egresses = spec.public_ip.map_or_else(|| json!({}), |ip| json!({ "public_gateways": [{ "ip": ip }] }));
        let vpcs = [NatPlacement::from(&spec.placement)];
        let body = NatRequest { settings: json!({ "region": self.region, "type": "PUBLIC", "egresses": egresses }), name: &spec.name, size: spec.size, vpcs: &vpcs, timeouts: spec.timeouts.into() };
        self.client.write::<NatAnswer>(Method::POST, [NAT_PATH], &body).await.map(|created| created.vpc_nat_gateway.into())
    }

    async fn update(&self, current: &NatGateway, size: NonZero<u64>, timeouts: TimeoutSeconds) -> Result<NatGateway, ProviderError> {
        let vpcs = current.placements.iter().map(NatPlacement::from).collect::<Vec<_>>();
        let body = NatRequest { settings: json!({}), name: &current.name, size, vpcs: &vpcs, timeouts: timeouts.into() };
        self.client.write::<NatAnswer>(Method::PUT, [NAT_PATH, &current.id], &body).await.map(|updated| updated.vpc_nat_gateway.into())
    }

    async fn delete(&self, current: &NatGateway) -> Result<(), ProviderError> { self.client.delete([NAT_PATH, &current.id]).await }
}

#[derive(Serialize)]
struct NatRequest<'spec> {
    #[serde(flatten)]
    settings: serde_json::Value,
    name: &'spec str,
    size: NonZero<u64>,
    vpcs: &'spec [NatPlacement],
    #[serde(flatten)]
    timeouts: WireTimeouts,
}

#[derive(Deserialize)]
struct NatAnswer {
    vpc_nat_gateway: NatResource,
}

#[serde_as]
#[derive(Deserialize)]
struct NatResource {
    id: String,
    name: String,
    region: String,
    state: NatResourceState,
    size: NonZero<u64>,
    vpcs: Vec<NatPlacement>,
    #[serde(flatten)]
    timeouts: WireTimeouts,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    egresses: Egresses,
}

impl From<NatResource> for NatGateway {
    fn from(native: NatResource) -> Self {
        Self {
            id: native.id,
            name: native.name,
            state: match native.state {
                NatResourceState::New | NatResourceState::Provisioning => NatState::Provisioning,
                NatResourceState::Active => NatState::Active,
                NatResourceState::Deleting => NatState::Deleting,
                NatResourceState::Error | NatResourceState::Invalid => NatState::Failed,
                NatResourceState::Unknown => NatState::Unknown,
            },
            size: native.size,
            placements: native.vpcs.into_iter().map(Placement::from).collect(),
            public_ips: native.egresses.public_gateways.into_iter().flat_map(|gateway| gateway.ipv4.into_iter().chain(gateway.ip)).collect(),
            timeouts: native.timeouts.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum NatResourceState {
    New,
    Provisioning,
    Active,
    Deleting,
    Error,
    Invalid,
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize)]
struct NatPlacement {
    #[serde(rename = "vpc_uuid")]
    network: String,
    #[serde(rename = "subnet_uuid", skip_serializing_if = "Option::is_none")]
    subnet: Option<String>,
    #[serde(default)]
    default_gateway: bool,
}

impl From<NatPlacement> for Placement {
    fn from(native: NatPlacement) -> Self { Self { network: native.network, subnet: native.subnet, default_gateway: native.default_gateway } }
}

impl From<&Placement> for NatPlacement {
    fn from(placement: &Placement) -> Self { Self { network: placement.network.clone(), subnet: placement.subnet.clone(), default_gateway: placement.default_gateway } }
}

#[derive(Serialize, Deserialize)]
struct WireTimeouts {
    #[serde(rename = "tcp_timeout_seconds", skip_serializing_if = "Option::is_none")]
    tcp: Option<NonZero<u64>>,
    #[serde(rename = "udp_timeout_seconds", skip_serializing_if = "Option::is_none")]
    udp: Option<NonZero<u64>>,
    #[serde(rename = "icmp_timeout_seconds", skip_serializing_if = "Option::is_none")]
    icmp: Option<NonZero<u64>>,
}

impl From<WireTimeouts> for TimeoutSeconds {
    fn from(WireTimeouts { tcp, udp, icmp }: WireTimeouts) -> Self { Self { tcp, udp, icmp } }
}

impl From<TimeoutSeconds> for WireTimeouts {
    fn from(TimeoutSeconds { tcp, udp, icmp }: TimeoutSeconds) -> Self { Self { tcp, udp, icmp } }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn default_prefix(spec: &NetworkSpec) -> Result<Ipv4Net, ProviderError> {
    let ranges = if spec.subnets.is_empty() { &spec.prefixes } else { &spec.subnets };
    let usable = ranges.iter().filter_map(|range| match range {
        IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(*prefix),
        IpNet::V4(_) | IpNet::V6(_) => None,
    });
    usable.min().ok_or_else(|| refused(ranges.iter().format(", "), "the default subnet must use a private IPv4 range between /16 and /28"))
}

fn is_subnet(range: &IpNet) -> bool { matches!(range, IpNet::V4(prefix) if (16..=24).contains(&prefix.prefix_len()) && prefix.network().is_private()) }

fn is_request(suffix: &str) -> bool { suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) }

fn unique<T>(resource: impl fmt::Display, found: impl Iterator<Item = T>) -> Result<Option<T>, ProviderError> { found.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, resource)) }

fn refused(resource: impl fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
