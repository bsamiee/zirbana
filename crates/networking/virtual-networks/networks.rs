use std::collections::BTreeSet;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::Progress;
use zirbana_accounts::{Provider, ProviderError};

#[cfg(all(any(feature = "azure", feature = "google"), any(feature = "aws", feature = "digitalocean")))]
use crate::operations::foreign;
use crate::operations::{Operation, Outcome};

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

macro_rules! dispatch {
    ($networks:expr, $provider:ident => $operation:expr) => {
        match $networks {
            #[cfg(feature = "aws")]
            Networks::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Networks::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Networks::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Networks::Google($provider) => $operation,
        }
    };
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Networks {
    #[cfg(feature = "aws")]
    Aws(aws::Networks),
    #[cfg(feature = "azure")]
    Azure(azure::Networks),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Networks),
    #[cfg(feature = "google")]
    Google(google::Networks),
}

impl Networks {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
        }
    }

    #[must_use]
    pub const fn repeats_creation(&self) -> bool { matches!(self.provider(), Provider::Azure | Provider::Google) }

    #[must_use]
    pub const fn routes_peerings(&self) -> bool { matches!(self.provider(), Provider::Aws) }

    #[must_use]
    pub fn matches(&self, spec: &NetworkSpec, network: &Network) -> bool {
        match self.provider() {
            Provider::Google => network.prefixes.is_empty(),
            Provider::Digitalocean => !network.prefixes.is_empty() && network.prefixes.iter().all(|prefix| spec.prefixes.iter().any(|range| range.contains(prefix))),
            _ => spec.prefixes.iter().copied().collect::<BTreeSet<_>>() == network.prefixes,
        }
    }

    pub fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => aws::network_range(spec).map(|_| ()),
            #[cfg(feature = "azure")]
            Self::Azure(_) => azure::check_ranges(spec),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => digitalocean::default_prefix(spec).map(|_| ()),
            #[cfg(feature = "google")]
            Self::Google(_) => google::check_ranges(spec),
        }
    }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { dispatch!(self, networks => networks.read(lookup).await) }

    pub async fn create(&self, spec: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> { dispatch!(self, networks => networks.create(spec, owner, request).await) }

    pub async fn delete(&self, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.read(Lookup::Owner(owner)).await? {
            Some(current) if self.is_unchanged(&current, expected) => {
                #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
                if let Some(operation) = self.disable_internet_access(&current, owner, request).await? {
                    return Ok(Some(operation));
                }
                dispatch!(self, networks => networks.delete(&current, request).await)
            }
            Some(_) => Err(ProviderError::configuration(self.provider(), owner, "the network's identity, prefixes or revision changed")),
            None => Ok(None),
        }
    }

    #[must_use]
    pub fn is_default_subnet(&self, spec: &SubnetSpec<'_>) -> bool { self.provider() == Provider::Digitalocean && spec.parent.prefixes.contains(&spec.prefix) }

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> { dispatch!(self, networks => networks.read_subnet(spec, lookup).await) }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        dispatch!(self, networks => networks.create_subnet(spec, owner, request).await)
    }

    pub async fn delete_subnet(&self, spec: &SubnetSpec<'_>, expected: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        (!self.is_default_subnet(spec)).ok_or_else(|| ProviderError::configuration(self.provider(), owner, "the network's default subnet is deleted with it"))?;
        match self.read_subnet(spec, Lookup::Owner(owner)).await? {
            Some(current) if self.is_unchanged(&current, expected) => dispatch!(self, networks => networks.delete_subnet(spec, &current, request).await),
            Some(_) => Err(ProviderError::configuration(self.provider(), owner, "the subnet's identity, prefix or revision changed")),
            None => match self {
                #[cfg(feature = "azure")]
                Self::Azure(networks) => networks.untag_subnet(&spec.parent.id, owner).await.map(|()| None),
                #[cfg(any(feature = "aws", feature = "digitalocean", feature = "google"))]
                _ => Ok(None),
            },
        }
    }

    #[cfg(any(feature = "azure", feature = "google"))]
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self {
            #[cfg(feature = "azure")]
            Self::Azure(networks) => networks.status(operation).await,
            #[cfg(feature = "google")]
            Self::Google(networks) => networks.status(operation).await,
            #[cfg(feature = "aws")]
            Self::Aws(_) => Err(foreign(Provider::Aws, operation)),
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Err(foreign(Provider::Digitalocean, operation)),
        }
    }

    fn is_unchanged(&self, current: &Network, expected: &Network) -> bool {
        is_same(self.provider(), &current.id, &expected.id)
            && is_same(self.provider(), &current.identity, &expected.identity)
            && current.prefixes == expected.prefixes
            && expected.revision.as_ref().is_none_or(|revision| current.revision.as_ref() == Some(revision))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "digitalocean", feature = "google"))]
fn ipv4(provider: Provider, owner: &str, prefix: IpNet) -> Result<ipnet::Ipv4Net, ProviderError> {
    match prefix {
        IpNet::V4(prefix) => Ok(prefix),
        IpNet::V6(_) => Err(ProviderError::configuration(provider, owner, "creation requires an IPv4 prefix")),
    }
}

pub(crate) fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => left.eq_ignore_ascii_case(right),
        #[cfg(feature = "google")]
        Provider::Google => zirbana_accounts::google::resource_path(left) == zirbana_accounts::google::resource_path(right),
        _ => left == right,
    }
}

#[must_use]
pub fn prefix_name(owner: &str, prefix: IpNet) -> String {
    match prefix {
        IpNet::V4(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
        IpNet::V6(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
    }
}
