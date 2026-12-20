use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use reqwest::Method;
use rsdo::types::{VpcnatgatewaysCreateBodyType, VpcnatgatewaysGetResponseVpcNatGatewayState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Account, missing, refuse};
use crate::network::Error;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NatPlacement {
    #[serde(rename = "vpc_uuid")]
    pub vpc: Uuid,
    #[serde(rename = "subnet_uuid", skip_serializing_if = "Option::is_none")]
    pub subnet: Option<Uuid>,
    #[serde(default)]
    pub default_gateway: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NatAttachment {
    #[serde(flatten)]
    pub placement: NatPlacement,
    pub gateway_ip: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatGateway {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub state: VpcnatgatewaysGetResponseVpcNatGatewayState,
    pub size: NonZero<u64>,
    #[serde(rename = "vpcs")]
    pub attachments: BTreeSet<NatAttachment>,
    #[serde(flatten)]
    pub timeouts: NatTimeouts,
    #[serde(default)]
    egresses: Egresses,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatTimeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp_timeout_seconds: Option<NonZero<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub udp_timeout_seconds: Option<NonZero<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icmp_timeout_seconds: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NatRequest<'scope> {
    pub name: &'scope str,
    pub region: &'scope str,
    pub size: NonZero<u64>,
    pub placement: NatPlacement,
    pub egress: Option<Ipv4Addr>,
    pub timeouts: NatTimeouts,
}

impl NatGateway {
    #[must_use]
    pub fn active(&self) -> bool { self.state == VpcnatgatewaysGetResponseVpcNatGatewayState::Active }

    #[must_use]
    pub fn attached(&self, desired: NatPlacement) -> bool { self.attachments.iter().map(|attachment| attachment.placement).eq([desired]) }

    #[must_use]
    pub fn public_ip(&self) -> Option<Ipv4Addr> { self.egresses.public_gateways.iter().filter_map(|gateway| gateway.ipv4.or(gateway.ip)).at_most_one().ok().flatten() }

    #[must_use]
    pub fn ready(&self, desired: &NatRequest<'_>) -> bool {
        self.active()
            && self.public_ip().is_some_and(|address| desired.egress.is_none_or(|required| required == address))
            && self.name == desired.name
            && self.region == desired.region
            && self.size == desired.size
            && self.attached(desired.placement)
            && matches(self.timeouts.tcp_timeout_seconds, desired.timeouts.tcp_timeout_seconds)
            && matches(self.timeouts.udp_timeout_seconds, desired.timeouts.udp_timeout_seconds)
            && matches(self.timeouts.icmp_timeout_seconds, desired.timeouts.icmp_timeout_seconds)
    }
}

fn matches(held: Option<NonZero<u64>>, expected: Option<NonZero<u64>>) -> bool { expected.is_none_or(|expected| Some(expected) == held) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account<'_> {
    pub async fn nat(&self, id: Uuid) -> Result<Option<NatGateway>, Error> {
        let found = self.read::<NatGateway>([NAT_PATH, &id.to_string()]).await?;
        found.map(|observed| (observed.id == id).then_some(observed).ok_or_else(|| missing(id))).transpose()
    }

    pub async fn nat_gateways(&self) -> Result<Vec<NatGateway>, Error> { self.list([NAT_PATH]).await.map_err(Error::from) }

    pub async fn create_nat(&self, desired: &NatRequest<'_>) -> Result<NatGateway, Error> {
        let body = Create {
            name: desired.name,
            region: desired.region,
            size: desired.size,
            timeouts: desired.timeouts,
            kind: VpcnatgatewaysCreateBodyType::Public,
            vpcs: [desired.placement],
            egresses: desired.egress.map(|ip| Egresses { public_gateways: vec![GatewayAddress { ip: Some(ip), ipv4: None }] }),
        };
        Ok(self.write(Method::POST, [NAT_PATH], &body).await?)
    }

    pub async fn resize_nat(&self, known: &NatGateway, size: NonZero<u64>, timeouts: NatTimeouts) -> Result<NatGateway, Error> {
        let known = self.fresh_nat(known).await?;
        let timeouts = NatTimeouts {
            tcp_timeout_seconds: timeouts.tcp_timeout_seconds.or(known.timeouts.tcp_timeout_seconds),
            udp_timeout_seconds: timeouts.udp_timeout_seconds.or(known.timeouts.udp_timeout_seconds),
            icmp_timeout_seconds: timeouts.icmp_timeout_seconds.or(known.timeouts.icmp_timeout_seconds),
        };
        match (known.size, known.timeouts) {
            (capacity, current_timeouts) if capacity == size && current_timeouts == timeouts => Ok(known),
            _ => {
                let vpcs = known.attachments.iter().map(|attachment| attachment.placement).collect::<Vec<_>>();
                let body = Resize { name: &known.name, size, timeouts, vpcs: &vpcs };
                Ok(self.write(Method::PUT, [NAT_PATH, &known.id.to_string()], &body).await?)
            }
        }
    }

    pub async fn retire_nat(&self, known: &NatGateway) -> Result<(), Error> {
        let observed = self.nat(known.id).await?;
        match observed {
            None => Ok(()),
            Some(current) if current.state == VpcnatgatewaysGetResponseVpcNatGatewayState::Deleting => Ok(()),
            Some(current) if current == *known => self.remove([NAT_PATH, &current.id.to_string()]).await,
            Some(_) => Err(refuse(&known.name, "the NAT gateway changed after it was observed")),
        }
    }

    async fn fresh_nat(&self, known: &NatGateway) -> Result<NatGateway, Error> {
        self.nat(known.id).await?.filter(|current| current == known).ok_or_else(|| refuse(&known.name, "the NAT gateway changed after it was observed"))
    }
}

// --- [WIRE_MODELS] ---------------------------------------------------------------------

const NAT_PATH: &str = "vpc_nat_gateways";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Egresses {
    #[serde(default)]
    public_gateways: Vec<GatewayAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct GatewayAddress {
    #[serde(skip_serializing_if = "Option::is_none")]
    ip: Option<Ipv4Addr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ipv4: Option<Ipv4Addr>,
}

#[derive(Serialize)]
struct Create<'scope> {
    name: &'scope str,
    region: &'scope str,
    size: NonZero<u64>,
    #[serde(flatten)]
    timeouts: NatTimeouts,
    #[serde(rename = "type")]
    kind: VpcnatgatewaysCreateBodyType,
    vpcs: [NatPlacement; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    egresses: Option<Egresses>,
}

#[derive(Serialize)]
struct Resize<'scope> {
    name: &'scope str,
    size: NonZero<u64>,
    vpcs: &'scope [NatPlacement],
    #[serde(flatten)]
    timeouts: NatTimeouts,
}
