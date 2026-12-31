use core::net::{IpAddr, Ipv4Addr};
use core::{fmt, num::NonZero};
use std::{borrow::Cow, collections::BTreeSet};

use bytesize::ByteSize;
use ipnet::{IpNet, Ipv4Net};
use jiff::{SignedDuration, Timestamp};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::Server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AdministratorSource {
    Caller,
    SecretStore,
    Supplier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firewall {
    SecurityGroups,
    OpenWithoutSources,
    ShutWithoutSources,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub engines: &'static [Engine] = &[Engine::Postgres],
    pub administrator: AdministratorSource = AdministratorSource::Caller,
    pub firewall: Firewall = Firewall::ShutWithoutSources,
    pub opens_alone: bool = false,
    pub most_nodes: NonZero<u32> = NonZero::new(2).unwrap(),
    pub sizes_storage: bool = true,
    pub suspends: bool = false,
}

impl Capabilities {
    pub fn admits_everyone(self, sources: &BTreeSet<Source>) -> bool { sources.contains(&Source::EVERYONE) || sources.is_empty() && self.firewall == Firewall::OpenWithoutSources }
}

// --- [PARTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Engine {
    #[display("PostgreSQL")]
    Postgres,
    Valkey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Capacity {
    pub size: String,
    pub nodes: Option<NonZero<u32>>,
    pub storage_bytes: Option<NonZero<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_timeout: Option<SuspendTimeout> = None,
}

impl Capacity {
    pub fn satisfies(&self, desired: &Self) -> bool {
        self.size.eq_ignore_ascii_case(&desired.size)
            && (desired.nodes.is_none() || self.nodes == desired.nodes)
            && self.storage_bytes >= desired.storage_bytes
            && (desired.suspend_timeout.is_none() || self.suspend_timeout == desired.suspend_timeout)
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.size)?;
        self.nodes.iter().try_for_each(|nodes| write!(formatter, " on {nodes} nodes"))?;
        self.storage_bytes.iter().try_for_each(|bytes| write!(formatter, " with {}", ByteSize(bytes.get())))?;
        match self.suspend_timeout {
            Some(SuspendTimeout::After(idle)) => write!(formatter, ", suspended after {idle:#} without use"),
            Some(SuspendTimeout::Never) => formatter.write_str(", never suspended"),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SuspendTimeout {
    Never,
    After(#[schemars(with = "String")] SignedDuration),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_zone: Option<String>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub public: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[display("{_0}")]
    Network(IpNet),
    #[display("machine {_0}")]
    Machine(String),
    #[display("tag {_0}")]
    Tag(String),
    #[display("security group {_0}")]
    SecurityGroup(String),
    #[display("{_0}")]
    Other(String),
}

impl Source {
    pub const EVERYONE: Self = Self::Network(IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::UNSPECIFIED, 0)));

    pub fn contains(&self, network: &IpNet) -> bool {
        match self {
            Self::Network(admitted) => admitted.contains(network),
            Self::Machine(_) | Self::Tag(_) | Self::SecurityGroup(_) | Self::Other(_) => false,
        }
    }

    pub fn rules<Rule>(sources: &BTreeSet<Self>, provider: Provider, requirement: &'static str, encode: impl Fn(&Self) -> Option<Rule>) -> Result<Vec<Rule>, ProviderError> {
        sources.iter().map(|source| encode(source).ok_or_else(|| provider.refuse(source, Refusal::Unsupported(requirement)))).collect()
    }
}

impl From<String> for Source {
    fn from(range: String) -> Self { range.parse::<IpNet>().or_else(|_| range.parse::<IpAddr>().map(IpNet::from)).map_or(Self::Other(range), Self::Network) }
}

#[derive(Debug, Clone)]
pub struct Login {
    pub user: String,
    pub password: SecretString,
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub enum Origin<'input> {
    Empty { engine: Engine, version: Option<&'input str>, administrator: Option<&'input Login> },
    Restored { server: &'input str, point: &'input Point },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Point {
    #[display("now")]
    Latest,
    #[display("backup {_0}")]
    Backup(String),
    #[display("{_0}")]
    Time(#[schemars(with = "String")] Timestamp),
}

impl Point {
    #[cfg(any(feature = "azure", feature = "digitalocean"))]
    pub(crate) fn timestamp_text(&self) -> Option<String> {
        match self {
            Self::Latest => None,
            Self::Backup(at) => Some(at.clone()),
            Self::Time(at) => Some(at.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request<'input> {
    pub name: &'input str,
    pub origin: Origin<'input>,
    pub capacity: &'input Capacity,
    pub network: Option<&'input Network>,
    pub sources: Option<&'input BTreeSet<Source>>,
    pub expires_at: Option<Timestamp> = None,
}

impl<'input> Request<'input> {
    pub fn change(&self, capabilities: Capabilities) -> Change<'input> {
        let managed_administrator = matches!(self.origin, Origin::Restored { .. }) && capabilities.administrator == AdministratorSource::SecretStore;
        Change { capacity: Some(self.capacity), sources: self.sources.map(SourceChange::Replace), expires_at: self.expires_at, managed_administrator }
    }

    pub(crate) fn check(&self, provider: Provider, capabilities: Capabilities) -> Result<(), ProviderError> {
        let refusal = match self.origin {
            Origin::Empty { engine, .. } if !capabilities.engines.contains(&engine) => Some(Refusal::Unsupported("the provider does not run this engine")),
            Origin::Empty { administrator: Some(_), .. } if capabilities.administrator == AdministratorSource::Supplier =>
                Some(Refusal::Unsupported("the provider draws the login of the administrator")),
            Origin::Empty { .. } | Origin::Restored { .. } => self.change(capabilities).missing(None).refusal(capabilities),
        };
        refusal.map_or(Ok(()), |refusal| Err(provider.refuse(self.name, refusal)))
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change<'input> {
    pub capacity: Option<&'input Capacity> = None,
    pub sources: Option<SourceChange<'input>> = None,
    pub expires_at: Option<Timestamp> = None,
    pub managed_administrator: bool = false,
}

impl<'input> Change<'input> {
    pub(crate) fn missing(&self, server: Option<&Server>) -> Missing<'input> {
        let (current, admitted) = (server.and_then(|server| server.capacity.as_ref()), server.and_then(|server| server.sources.as_ref()));
        let holder = server.and_then(|server| server.administrator.as_ref()).map(|administrator| administrator.password);
        let capacity = self.capacity.filter(|desired| !current.is_some_and(|current| current.satisfies(desired))).map(|desired| Capacity {
            nodes: desired.nodes.filter(|nodes| current.and_then(|current| current.nodes) != Some(*nodes)),
            storage_bytes: desired.storage_bytes.filter(|bytes| current.and_then(|current| current.storage_bytes) < Some(*bytes)),
            ..desired.clone()
        });
        Missing {
            capacity,
            sources: self.sources.and_then(|change| change.outcome(admitted)).filter(|desired| Some(&**desired) != admitted),
            expires_at: self.expires_at.filter(|desired| server.and_then(|server| server.expires_at).map(Timestamp::as_second) != Some(desired.as_second())),
            managed_administrator: self.managed_administrator && holder != Some(AdministratorSource::SecretStore),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Missing<'input> {
    pub capacity: Option<Capacity>,
    pub sources: Option<Cow<'input, BTreeSet<Source>>>,
    pub expires_at: Option<Timestamp>,
    pub managed_administrator: bool,
}

impl Missing<'_> {
    pub(crate) fn refusal(&self, capabilities: Capabilities) -> Option<Refusal> {
        let (capacity, sources) = (self.capacity.as_ref(), self.sources.as_deref());
        let is_opened_beside_others = sources.is_some_and(|sources| sources.len() > 1 && sources.contains(&Source::EVERYONE));
        let unsupported = [
            (self.managed_administrator && capabilities.administrator != AdministratorSource::SecretStore, "the provider keeps no password of an administrator in a secret store"),
            (sources.is_some_and(BTreeSet::is_empty) && capabilities.firewall != Firewall::ShutWithoutSources, "the provider has no server that admits nobody. State who connects"),
            (is_opened_beside_others && capabilities.opens_alone, "where every address is admitted, the provider has no other rule"),
            (capacity.is_some_and(|capacity| capacity.nodes > Some(capabilities.most_nodes)), "the provider runs no server on that many nodes"),
            (capacity.is_some_and(|capacity| capacity.suspend_timeout.is_some()) && !capabilities.suspends, "the compute of the provider always runs"),
            (capacity.is_some_and(|capacity| capacity.storage_bytes.is_some()) && !capabilities.sizes_storage, "storage grows with the data"),
        ];
        unsupported.into_iter().find_map(|(is_stated, reason)| is_stated.then_some(Refusal::Unsupported(reason)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceChange<'input> {
    Replace(&'input BTreeSet<Source>),
    Admit(&'input Source),
    Withdraw(&'input Source),
}

impl<'input> SourceChange<'input> {
    fn outcome(self, admitted: Option<&BTreeSet<Source>>) -> Option<Cow<'input, BTreeSet<Source>>> {
        match self {
            Self::Replace(desired) => Some(Cow::Borrowed(desired)),
            Self::Admit(source) => admitted.map(|admitted| Cow::Owned(admitted | &[source.clone()].into())),
            Self::Withdraw(source) => admitted.map(|admitted| Cow::Owned(admitted - &[source.clone()].into())),
        }
    }
}
