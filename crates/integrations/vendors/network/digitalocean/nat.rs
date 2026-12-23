use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Account, missing, refuse};
use crate::account::Provider;
use crate::errors::VendorsError;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NatState {
    New,
    Provisioning,
    Active,
    Deleting,
    Error,
    Invalid,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatGateway {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub state: NatState,
    pub size: NonZero<u64>,
    #[serde(rename = "vpcs")]
    pub attachments: BTreeSet<NatAttachment>,
    #[serde(flatten)]
    pub timeouts: NatTimeouts,
    #[serde(default, deserialize_with = "serde_with::As::<serde_with::DefaultOnNull>::deserialize")]
    egresses: Egresses,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NatTimeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "tcp_timeout_seconds")]
    pub tcp: Option<NonZero<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "udp_timeout_seconds")]
    pub udp: Option<NonZero<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "icmp_timeout_seconds")]
    pub icmp: Option<NonZero<u64>>,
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
    pub fn active(&self) -> bool { self.state == NatState::Active }

    #[must_use]
    pub fn attached(&self, desired: NatPlacement) -> bool { self.attachments.iter().map(|attachment| attachment.placement).eq([desired]) }

    #[must_use]
    pub fn public_ip(&self) -> Option<Ipv4Addr> {
        self.egresses.public_gateways.iter().flat_map(|gateway| gateway.ipv4.into_iter().chain(gateway.ip)).dedup().exactly_one().ok()
    }

    #[must_use]
    pub fn ready(&self, desired: &NatRequest<'_>) -> bool {
        self.active()
            && self.public_ip().is_some_and(|address| desired.egress.is_none_or(|required| required == address))
            && self.name == desired.name
            && self.region == desired.region
            && self.size == desired.size
            && self.attached(desired.placement)
            && matches(self.timeouts.tcp, desired.timeouts.tcp)
            && matches(self.timeouts.udp, desired.timeouts.udp)
            && matches(self.timeouts.icmp, desired.timeouts.icmp)
    }
}

fn matches(held: Option<NonZero<u64>>, expected: Option<NonZero<u64>>) -> bool { expected.is_none_or(|expected| Some(expected) == held) }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn nat(&self, id: Uuid) -> Result<Option<NatGateway>, VendorsError> {
        let found = self.read::<NatGateway>([NAT_PATH, &id.to_string()]).await?;
        found.map(|observed| (observed.id == id).then_some(observed).ok_or_else(|| missing(id))).transpose()
    }

    pub async fn nat_gateways(&self) -> Result<Vec<NatGateway>, VendorsError> { self.list([NAT_PATH]).await }

    pub async fn create_nat(&self, desired: &NatRequest<'_>) -> Result<NatGateway, VendorsError> {
        let body = Create {
            name: desired.name,
            region: desired.region,
            size: desired.size,
            timeouts: desired.timeouts,
            kind: "PUBLIC",
            vpcs: [desired.placement],
            egresses: desired.egress.map(|ip| Egresses { public_gateways: vec![GatewayAddress { ip: Some(ip), ipv4: None }] }),
        };
        self.write(Method::POST, [NAT_PATH], &body).await
    }

    pub async fn resize_nat(&self, known: &NatGateway, size: NonZero<u64>, timeouts: NatTimeouts) -> Result<NatGateway, VendorsError> {
        let current = match self.nat(known.id).await? {
            None => return Err(VendorsError::MissingInstance { provider: Provider::Digitalocean, id: known.id.to_string() }),
            Some(current) if current == *known => current,
            Some(_) => return Err(refuse(&known.name, "the NAT gateway changed after it was observed")),
        };
        let timeouts = NatTimeouts { tcp: timeouts.tcp.or(current.timeouts.tcp), udp: timeouts.udp.or(current.timeouts.udp), icmp: timeouts.icmp.or(current.timeouts.icmp) };
        match (current.size, current.timeouts, current.active()) {
            (capacity, current_timeouts, _) if capacity == size && current_timeouts == timeouts => Ok(current),
            (_, _, false) => Err(refuse(&current.name, "the NAT gateway is not active")),
            (_, _, true) => {
                let vpcs = current.attachments.iter().map(|attachment| attachment.placement).collect::<Vec<_>>();
                let body = Resize { name: &current.name, size, vpcs: &vpcs, timeouts };
                let updated = self.write::<NatGateway>(Method::PUT, [NAT_PATH, &current.id.to_string()], &body).await?;
                (updated.id == current.id).then_some(updated).ok_or_else(|| missing(current.id).unconfirmed())
            }
        }
    }

    pub async fn retire_nat(&self, known: &NatGateway) -> Result<(), VendorsError> {
        let observed = self.nat(known.id).await?;
        match observed {
            None => Ok(()),
            Some(current) if current.state == NatState::Deleting => Ok(()),
            Some(current) if current == *known => self.remove([NAT_PATH, &current.id.to_string()]).await,
            Some(_) => Err(refuse(&known.name, "the NAT gateway changed after it was observed")),
        }
    }
}

// --- [WIRE_MODELS] ---------------------------------------------------------------------

const NAT_PATH: &str = "vpc_nat_gateways";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Egresses {
    #[serde(default, deserialize_with = "serde_with::As::<serde_with::DefaultOnNull>::deserialize")]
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
    kind: &'static str,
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
