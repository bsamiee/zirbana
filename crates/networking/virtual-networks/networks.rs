use core::any::Any;
use core::fmt::Debug;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::internet_access::{IngressRule, InternetAccess};
use crate::nat_gateways::NatGateways;
use crate::outcome::Outcome;
use crate::peerings::PeeringProvider;
use crate::routes::RouteProvider;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MODEL]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub id: String,
    pub identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub prefixes: BTreeSet<IpNet>,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSpec {
    pub prefixes: Vec<IpNet>,
    pub subnets: Vec<IpNet>,
}

#[derive(Debug, Clone, Copy)]
pub struct SubnetSpec<'network> {
    pub parent: &'network Network,
    pub prefix: IpNet,
    pub location: Option<&'network str>,
}

#[derive(Debug, Clone, Copy)]
pub enum Lookup<'network> {
    Id(&'network str),
    Owner(&'network str),
}

impl<'network> Lookup<'network> {
    pub(crate) const fn subject(self) -> &'network str {
        let (Self::Id(subject) | Self::Owner(subject)) = self;
        subject
    }
}

// --- [PROVIDERS]

#[async_trait(?Send)]
pub trait NetworkProvider: Any + Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn repeats_creation(&self) -> bool { false }

    fn routes_peerings(&self) -> bool { false }

    fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool { spec.prefixes.iter().copied().collect::<BTreeSet<_>>() == network.prefixes }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError>;

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError>;

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError>;

    async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError>;

    async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    fn is_default_subnet(&self, _: &SubnetSpec<'_>) -> bool { false }

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError>;

    async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError>;

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn forget_subnet(&self, _: &SubnetSpec<'_>, _: &str, _: Uuid) -> Result<(), ProviderError> { Ok(()) }

    fn filters_traffic(&self) -> bool { true }

    async fn internet_access(&self, _: &Network, _: &NetworkSpec, _: &str) -> Result<Option<InternetAccess>, ProviderError> { Ok(None) }

    async fn open(&self, _: &Network, _: &NetworkSpec, _: &BTreeSet<IngressRule>, _: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn close(&self, _: &Network, _: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    fn nat_gateways(&self) -> Option<NatGateways> { None }

    fn routes(&self, network: &Network, subnet: &Network, owner: &str) -> Arc<dyn RouteProvider>;

    fn peering(&self, name: &str, local: &Network, remote: (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>>;
}

#[derive(Debug, Clone)]
pub struct Networks(pub(crate) Arc<dyn NetworkProvider>);

impl<P> From<P> for Networks
where P: NetworkProvider
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl Networks {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    #[must_use]
    pub fn repeats_creation(&self) -> bool { self.0.repeats_creation() }

    #[must_use]
    pub fn routes_peerings(&self) -> bool { self.0.routes_peerings() }

    #[must_use]
    pub fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool { self.0.matches(spec, network) }

    pub fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { self.0.check(spec) }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { self.0.read(lookup).await }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> { self.0.create(spec, owner, request).await }

    pub async fn delete(&self, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(current) = self.unchanged(self.read(Lookup::Owner(owner)).await?, expected, owner)? else { return Ok(None) };
        match self.0.close(&current, owner, request).await? {
            None => self.0.delete(&current, request).await,
            closing => Ok(closing),
        }
    }

    #[must_use]
    pub fn is_default_subnet(&self, spec: &SubnetSpec<'_>) -> bool { self.0.is_default_subnet(spec) }

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { self.0.read_subnet(spec, lookup).await }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> { self.0.create_subnet(spec, owner, request).await }

    pub async fn delete_subnet(&self, spec: &SubnetSpec<'_>, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        (!self.is_default_subnet(spec)).ok_or_else(|| ProviderError::configuration(self.provider(), owner, "the network's default subnet is deleted with it"))?;
        match self.unchanged(self.read_subnet(spec, Lookup::Owner(owner)).await?, expected, owner)? {
            Some(current) => self.0.delete_subnet(spec, &current, request).await,
            None => self.0.forget_subnet(spec, owner, request).await.map(|()| None),
        }
    }

    fn unchanged(&self, current: Option<Network>, expected: &Network, owner: &str) -> Result<Option<Network>, ProviderError> {
        let is_changed = current.as_ref().is_some_and(|current| {
            (&current.id, &current.identity, &current.prefixes) != (&expected.id, &expected.identity, &expected.prefixes) || expected.revision.is_some() && current.revision != expected.revision
        });
        (!is_changed).then_some(current).ok_or_else(|| ProviderError::configuration(self.provider(), owner, "its identity, prefixes or revision changed"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn prefix_name(owner: &str, prefix: IpNet) -> String {
    match prefix {
        IpNet::V4(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
        IpNet::V6(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
    }
}
