use core::any::Any;
use core::fmt::Debug;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::internet_access::IngressProvider;
use crate::nat_gateways::NatGateways;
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

impl Network {
    pub(crate) fn is_same(&self, other: &Self) -> bool { (&self.id, &self.identity, &self.prefixes) == (&other.id, &other.identity, &other.prefixes) }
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

#[derive(Debug)]
pub enum Outcome<T> {
    Ready(T),
    Pending { resource: String, operation: Operation },
}

#[derive(Debug, Clone, Copy)]
pub enum Lookup<'network> {
    Id(&'network str),
    Owner(&'network str),
}

impl<'network> Lookup<'network> {
    #[must_use]
    pub const fn subject(self) -> &'network str {
        let (Self::Id(subject) | Self::Owner(subject)) = self;
        subject
    }
}

// --- [PROVIDERS]

#[async_trait]
pub trait NetworkProvider: IngressProvider + Any + Debug + Send + Sync {
    fn provider(&self) -> Provider;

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

    async fn subnet_metadata(&self, _: &SubnetSpec<'_>, _: &str) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn forget_subnet(&self, _: &SubnetSpec<'_>, _: &str, _: Uuid) -> Result<(), ProviderError> { Ok(()) }

    fn nat_gateways(&self) -> Option<NatGateways> { None }

    fn routes(&self, network: &Network, subnet: &Network, owner: &str) -> Arc<dyn RouteProvider>;

    fn peering(&self, _: &str, _: &Network, _: (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> { None }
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
    pub fn routes_peerings(&self) -> bool { self.0.routes_peerings() }

    #[must_use]
    pub fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool { self.0.matches(spec, network) }

    pub fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { self.0.check(spec) }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { self.0.read(lookup).await }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        match self.read(Lookup::Owner(owner)).await? {
            Some(held) if self.matches(spec, &held) => Ok(Outcome::Ready(held)),
            Some(_) => Err(ProviderError::configuration(self.provider(), owner, "its owner holds a network of other address ranges")),
            None => self.0.create(spec, owner, request).await,
        }
    }

    pub async fn delete(&self, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(current) = self.unchanged(self.read(Lookup::Owner(owner)).await?, expected, owner)? else { return Ok(None) };
        match self.0.close(&current, owner, request).await? {
            None if current.revision.is_some() => match self.unchanged(self.read(Lookup::Owner(owner)).await?, &Network { revision: None, ..current }, owner)? {
                Some(current) => self.0.delete(&current, request).await,
                None => Ok(None),
            },
            None => self.0.delete(&current, request).await,
            closing => Ok(closing),
        }
    }

    #[must_use]
    pub fn is_default_subnet(&self, spec: &SubnetSpec<'_>) -> bool { self.0.is_default_subnet(spec) }

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { self.0.read_subnet(spec, lookup).await }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        match self.read_subnet(spec, Lookup::Owner(owner)).await? {
            Some(held) if held.prefixes.contains(&spec.prefix.trunc()) => Ok(Outcome::Ready(held)),
            Some(_) => Err(ProviderError::configuration(self.provider(), owner, "its owner holds a subnet of another address range")),
            None => self.0.create_subnet(spec, owner, request).await,
        }
    }

    pub async fn delete_subnet(&self, spec: &SubnetSpec<'_>, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        (!self.is_default_subnet(spec)).ok_or_else(|| ProviderError::configuration(self.provider(), owner, "the network's default subnet is deleted with it"))?;
        let operation = match self.unchanged(self.read_subnet(spec, Lookup::Owner(owner)).await?, expected, owner)? {
            Some(current) => self.0.delete_subnet(spec, &current, request).await?,
            None => None,
        };
        match operation {
            Some(operation) => Ok(Some(operation)),
            None => self.forget_subnet(spec, owner, request).await.map(|()| None),
        }
    }

    pub async fn subnet_metadata(&self, spec: &SubnetSpec<'_>, owner: &str) -> Result<Option<String>, ProviderError> { self.0.subnet_metadata(spec, owner).await }

    pub async fn forget_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<(), ProviderError> { self.0.forget_subnet(spec, owner, request).await }

    fn unchanged(&self, current: Option<Network>, expected: &Network, owner: &str) -> Result<Option<Network>, ProviderError> {
        unchanged(self.provider(), owner, current, |current| current.is_same(expected) && (expected.revision.is_none() || current.revision == expected.revision))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unchanged<T>(provider: Provider, resource: &str, current: Option<T>, is_same: impl FnOnce(&T) -> bool) -> Result<Option<T>, ProviderError> {
    current.as_ref().is_none_or(is_same).then_some(current).ok_or_else(|| ProviderError::configuration(provider, resource, "it changed after it was read"))
}

#[must_use]
pub fn prefix_name(owner: &str, prefix: IpNet) -> String {
    match prefix {
        IpNet::V4(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
        IpNet::V6(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
    }
}
