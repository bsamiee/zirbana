use core::net::Ipv4Addr;
use core::num::NonZero;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;

use super::{NatGateway, NatSpec, NatState, Placement, TimeoutSeconds};
use crate::networks::Lookup;
use crate::networks::digitalocean::{identified, missing, parse_id, refused, unique};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "vpc_nat_gateways";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct NatGateways {
    pub client: Client,
    pub region: String,
}

impl NatGateways {
    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<NatGateway>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_nat_gateways: Vec<Native>,
        }
        let found = match lookup {
            Lookup::Id(id) => {
                let id = parse_id(id)?;
                identified(id, self.client.find::<Single>([PATH, &id.to_string()]).await?.map(|answer| answer.vpc_nat_gateway), |gateway| gateway.id)?
            }
            Lookup::Owner(owner) => {
                let listed = self.client.list([PATH], [], |page: Listing| page.vpc_nat_gateways).await?;
                unique(owner, listed.into_iter().filter(|gateway| gateway.name == owner))?
            }
        };
        found.as_ref().is_none_or(|gateway| gateway.region == self.region).ok_or_else(|| refused(lookup.subject(), "the NAT gateway belongs to another region"))?;
        Ok(found.map(NatGateway::from))
    }

    pub async fn create(&self, spec: &NatSpec) -> Result<NatGateway, ProviderError> {
        #[derive(Serialize)]
        struct Create<'spec> {
            name: &'spec str,
            region: &'spec str,
            size: NonZero<u64>,
            #[serde(flatten)]
            timeouts: WireTimeouts,
            #[serde(rename = "type")]
            kind: &'static str,
            vpcs: [Attachment; 1],
            #[serde(skip_serializing_if = "Option::is_none")]
            egresses: Option<Egresses>,
        }

        let body = Create {
            name: &spec.name,
            region: &self.region,
            size: spec.size,
            timeouts: spec.timeouts.into(),
            kind: "PUBLIC",
            vpcs: [Attachment::try_from(&spec.placement)?],
            egresses: spec.public_ip.map(|ip| Egresses { public_gateways: vec![PublicGateway { ip: Some(ip), ipv4: None }] }),
        };
        self.client.write::<Single>(Method::POST, [PATH], &body).await.map(|created| created.vpc_nat_gateway.into())
    }

    pub async fn update(&self, known: &NatGateway, size: NonZero<u64>, timeouts: TimeoutSeconds) -> Result<NatGateway, ProviderError> {
        #[derive(Serialize)]
        struct Update<'spec> {
            name: &'spec str,
            size: NonZero<u64>,
            vpcs: Vec<Attachment>,
            #[serde(flatten)]
            timeouts: WireTimeouts,
        }

        let current = self.read(Lookup::Id(&known.id)).await?.ok_or_else(|| refused(&known.id, "the NAT gateway no longer exists"))?;
        (current == *known).ok_or_else(|| refused(&known.name, "the NAT gateway changed after it was observed"))?;
        let desired = timeouts.or(current.timeouts);
        if current.size == size && current.timeouts == desired {
            return Ok(current);
        }
        current.is_active().ok_or_else(|| refused(&current.name, "the NAT gateway is not active"))?;
        let vpcs = current.placements.iter().map(Attachment::try_from).collect::<Result<_, _>>()?;
        let body = Update { name: &current.name, size, vpcs, timeouts: desired.into() };
        let updated = NatGateway::from(self.client.write::<Single>(Method::PUT, [PATH, &current.id], &body).await?.vpc_nat_gateway);
        if updated.id == current.id { Ok(updated) } else { Err(missing(current.id).unconfirmed()) }
    }

    pub async fn delete(&self, known: &NatGateway) -> Result<(), ProviderError> {
        match self.read(Lookup::Id(&known.id)).await? {
            None => Ok(()),
            Some(current) if current.state == NatState::Deleting => Ok(()),
            Some(current) if current == *known => self.client.delete([PATH, &current.id]).await,
            Some(_) => Err(refused(&known.name, "the NAT gateway changed after it was observed")),
        }
    }
}

#[derive(Deserialize)]
struct Single {
    vpc_nat_gateway: Native,
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: Uuid,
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
            id: native.id.to_string(),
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
    network: Uuid,
    #[serde(rename = "subnet_uuid", skip_serializing_if = "Option::is_none")]
    subnet: Option<Uuid>,
    #[serde(default)]
    default_gateway: bool,
}

impl From<Attachment> for Placement {
    fn from(native: Attachment) -> Self { Self { network: native.network.to_string(), subnet: native.subnet.map(|id| id.to_string()), default_gateway: native.default_gateway } }
}

impl TryFrom<&Placement> for Attachment {
    type Error = ProviderError;

    fn try_from(placement: &Placement) -> Result<Self, Self::Error> {
        Ok(Self { network: parse_id(&placement.network)?, subnet: placement.subnet.as_deref().map(parse_id).transpose()?, default_gateway: placement.default_gateway })
    }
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
#[derive(Default, Serialize, Deserialize)]
struct Egresses {
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    public_gateways: Vec<PublicGateway>,
}

#[derive(Serialize, Deserialize)]
struct PublicGateway {
    #[serde(skip_serializing_if = "Option::is_none")]
    ip: Option<Ipv4Addr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ipv4: Option<Ipv4Addr>,
}
