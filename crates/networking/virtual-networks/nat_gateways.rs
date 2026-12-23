use core::fmt::Debug;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};

use crate::networks::{Lookup, Networks};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "digitalocean")]
mod digitalocean;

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

#[async_trait(?Send)]
pub trait NatGatewayProvider: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<NatGateway>, ProviderError>;

    async fn create(&self, spec: &NatSpec) -> Result<NatGateway, ProviderError>;

    async fn update(&self, current: &NatGateway, size: NonZero<u64>, timeouts: TimeoutSeconds) -> Result<NatGateway, ProviderError>;

    async fn delete(&self, current: &NatGateway) -> Result<(), ProviderError>;
}

#[derive(Debug, Clone)]
pub struct NatGateways(Arc<dyn NatGatewayProvider>);

impl<P> From<P> for NatGateways
where P: NatGatewayProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl NatGateways {
    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<NatGateway>, ProviderError> { self.0.read(lookup).await }

    pub async fn create(&self, spec: &NatSpec) -> Result<NatGateway, ProviderError> { self.0.create(spec).await }

    pub async fn update(&self, known: &NatGateway, size: NonZero<u64>, timeouts: TimeoutSeconds) -> Result<NatGateway, ProviderError> {
        let current = self.unchanged(known).await?.ok_or_else(|| self.refused(known, "the NAT gateway no longer exists"))?;
        let desired = timeouts.or(current.timeouts);
        match (current.size, current.timeouts) == (size, desired) {
            true => Ok(current),
            false if current.is_active() => self.0.update(&current, size, desired).await,
            false => Err(self.refused(known, "the NAT gateway is not active")),
        }
    }

    pub async fn delete(&self, known: &NatGateway) -> Result<(), ProviderError> {
        match self.unchanged(known).await? {
            Some(current) if current.state != NatState::Deleting => self.0.delete(&current).await,
            _ => Ok(()),
        }
    }

    async fn unchanged(&self, known: &NatGateway) -> Result<Option<NatGateway>, ProviderError> {
        let current = self.read(Lookup::Id(&known.id)).await?;
        let is_changed = current.as_ref().is_some_and(|current| current != known && current.state != NatState::Deleting);
        (!is_changed).then_some(current).ok_or_else(|| self.refused(known, "the NAT gateway changed after it was observed"))
    }

    fn refused(&self, known: &NatGateway, reason: &'static str) -> ProviderError { ProviderError::configuration(self.0.provider(), &known.name, reason) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    #[must_use]
    pub fn nat_gateways(&self) -> Option<NatGateways> { self.0.nat_gateways() }
}
