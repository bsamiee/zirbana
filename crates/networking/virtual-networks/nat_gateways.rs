use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::networks::Networks;

// --- [MODULES] -------------------------------------------------------------------------

mod digitalocean;

pub use digitalocean::NatGateways;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NatGateway {
    pub id: String,
    pub name: String,
    pub state: NatState,
    pub size: NonZero<u64>,
    pub placements: BTreeSet<Placement>,
    pub public_ips: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

impl NatGateway {
    #[must_use]
    pub fn is_active(&self) -> bool { self.state == NatState::Active }

    #[must_use]
    pub fn is_placed(&self, placement: &Placement) -> bool { self.placements.iter().eq([placement]) }

    #[must_use]
    pub fn public_ip(&self) -> Option<Ipv4Addr> { self.public_ips.first().copied().filter(|_| self.public_ips.len() == 1) }

    #[must_use]
    pub fn matches(&self, spec: &NatSpec) -> bool {
        self.is_active()
            && self.public_ip().is_some_and(|address| spec.public_ip.is_none_or(|required| required == address))
            && self.name == spec.name
            && self.size == spec.size
            && self.is_placed(&spec.placement)
            && self.timeouts == spec.timeouts.or(self.timeouts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NatState {
    Provisioning,
    Active,
    Deleting,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub network: String,
    pub subnet: Option<String>,
    pub default_gateway: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutSeconds {
    pub tcp: Option<NonZero<u64>>,
    pub udp: Option<NonZero<u64>>,
    pub icmp: Option<NonZero<u64>>,
}

impl TimeoutSeconds {
    #[must_use]
    pub fn or(self, held: Self) -> Self { Self { tcp: self.tcp.or(held.tcp), udp: self.udp.or(held.udp), icmp: self.icmp.or(held.icmp) } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NatSpec {
    pub name: String,
    pub size: NonZero<u64>,
    pub placement: Placement,
    pub public_ip: Option<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    #[must_use]
    pub fn nat_gateways(&self) -> Option<NatGateways> {
        match self {
            Self::Digitalocean(networks) => Some(NatGateways { client: networks.client.clone(), region: networks.region.clone() }),
            #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
            _ => None,
        }
    }
}
