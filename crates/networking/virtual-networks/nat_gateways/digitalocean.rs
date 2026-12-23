use core::net::Ipv4Addr;
use core::num::NonZero;

use async_trait::async_trait;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use zirbana_accounts::{Provider, ProviderError};

use super::{NatGateway, NatGatewayProvider, NatSpec, NatState, Placement, TimeoutSeconds};
use crate::networks::Lookup;
use crate::networks::digitalocean::{Networks, PROVIDER, refused, unique};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "vpc_nat_gateways";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
impl NatGatewayProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<NatGateway>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_nat_gateways: Vec<Native>,
        }
        let found = match lookup {
            Lookup::Id(id) => self.client.find::<Single>([PATH, id]).await?.map(|answer| answer.vpc_nat_gateway),
            Lookup::Owner(owner) => {
                let listed = self.client.list([PATH], [], |page: Listing| page.vpc_nat_gateways).await?;
                unique(owner, listed.into_iter().filter(|gateway| gateway.name == owner))?
            }
        };
        found.as_ref().is_none_or(|gateway| gateway.region == self.region).ok_or_else(|| refused(lookup.subject(), "the NAT gateway belongs to another region"))?;
        Ok(found.map(NatGateway::from))
    }

    async fn create(&self, spec: &NatSpec) -> Result<NatGateway, ProviderError> {
        let egresses = spec.public_ip.map_or_else(|| json!({}), |ip| json!({ "public_gateways": [{ "ip": ip }] }));
        let vpcs = [Attachment::from(&spec.placement)];
        let body = Request { settings: json!({ "region": self.region, "type": "PUBLIC", "egresses": egresses }), name: &spec.name, size: spec.size, vpcs: &vpcs, timeouts: spec.timeouts.into() };
        self.client.write::<Single>(Method::POST, [PATH], &body).await.map(|created| created.vpc_nat_gateway.into())
    }

    async fn update(&self, current: &NatGateway, size: NonZero<u64>, timeouts: TimeoutSeconds) -> Result<NatGateway, ProviderError> {
        let vpcs = current.placements.iter().map(Attachment::from).collect::<Vec<_>>();
        let body = Request { settings: json!({}), name: &current.name, size, vpcs: &vpcs, timeouts: timeouts.into() };
        self.client.write::<Single>(Method::PUT, [PATH, &current.id], &body).await.map(|updated| updated.vpc_nat_gateway.into())
    }

    async fn delete(&self, current: &NatGateway) -> Result<(), ProviderError> { self.client.delete([PATH, &current.id]).await }
}

#[derive(Serialize)]
struct Request<'spec> {
    #[serde(flatten)]
    settings: serde_json::Value,
    name: &'spec str,
    size: NonZero<u64>,
    vpcs: &'spec [Attachment],
    #[serde(flatten)]
    timeouts: WireTimeouts,
}

#[derive(Deserialize)]
struct Single {
    vpc_nat_gateway: Native,
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    region: String,
    state: State,
    size: NonZero<u64>,
    vpcs: Vec<Attachment>,
    #[serde(flatten)]
    timeouts: WireTimeouts,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    egresses: Egresses,
}

impl From<Native> for NatGateway {
    fn from(native: Native) -> Self {
        Self {
            id: native.id,
            name: native.name,
            state: match native.state {
                State::New | State::Provisioning => NatState::Provisioning,
                State::Active => NatState::Active,
                State::Deleting => NatState::Deleting,
                State::Error | State::Invalid => NatState::Failed,
                State::Unknown => NatState::Unknown,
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
enum State {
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
struct Attachment {
    #[serde(rename = "vpc_uuid")]
    network: String,
    #[serde(rename = "subnet_uuid", skip_serializing_if = "Option::is_none")]
    subnet: Option<String>,
    #[serde(default)]
    default_gateway: bool,
}

impl From<Attachment> for Placement {
    fn from(native: Attachment) -> Self { Self { network: native.network, subnet: native.subnet, default_gateway: native.default_gateway } }
}

impl From<&Placement> for Attachment {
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
