#[cfg(any(feature = "digitalocean", feature = "google", feature = "neon"))]
use core::net::IpAddr;
use core::net::Ipv4Addr;
use core::{fmt, iter, num::NonZero};
use std::{borrow::Cow, collections::BTreeSet};

use bytesize::ByteSize;
use ipnet::{IpNet, Ipv4Net};
use jiff::{SignedDuration, Timestamp};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::Refusal;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::{Provider, ProviderError};

use super::Server;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CAPACITY: &str = "capacity";
pub(super) const EXPIRES_AT: &str = "expiresAt";
pub(super) const MANAGED_ADMINISTRATOR: &str = "managedAdministrator";
pub const SOURCES: &str = "sources";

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
    pub sizes_storage: bool = true,
    pub suspends: bool = false,
}

impl Capabilities {
    #[must_use]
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
    #[must_use]
    pub fn satisfies(&self, desired: &Self) -> bool {
        self.size.eq_ignore_ascii_case(&desired.size)
            && (desired.nodes.is_none() || self.nodes == desired.nodes)
            && self.storage_bytes >= desired.storage_bytes
            && (desired.suspend_timeout.is_none() || self.suspend_timeout == desired.suspend_timeout)
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(super) fn increased_storage(&self, current: Option<&Self>) -> Option<NonZero<u64>> { self.storage_bytes.filter(|bytes| Some(*bytes) > current.and_then(|current| current.storage_bytes)) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    pub(super) fn resize_settings<Count>(&self, current: Option<&Self>, provider: Provider) -> Result<(Option<bool>, Option<Count>), ProviderError>
    where Count: TryFrom<u64, Error: Into<Box<dyn core::error::Error + Send + Sync>>> {
        let has_standby = match self.nodes.filter(|nodes| current.and_then(|current| current.nodes) != Some(*nodes)).map(NonZero::get) {
            None => Ok(None),
            Some(nodes @ 1..=2) => Ok(Some(nodes == 2)),
            Some(_) => Err(provider.refuse(self, Refusal::Unsupported("the provider keeps one standby at most"))),
        }?;
        Ok((has_standby, self.increased_storage(current).map(|bytes| provider.gibibytes(bytes)).transpose()?))
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    pub(super) fn from_gibibytes(size: String, has_standby: bool, gibibytes: Option<impl TryInto<u64>>) -> Self {
        let storage_bytes = gibibytes.and_then(|gibibytes| NonZero::new(gibibytes.try_into().ok()?.checked_mul(bytesize::GIB)?));
        Self { size, nodes: NonZero::new(1 + u32::from(has_standby)), storage_bytes, .. }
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

    #[must_use]
    pub fn contains(&self, network: &IpNet) -> bool {
        match self {
            Self::Network(admitted) => admitted.contains(network),
            Self::Machine(_) | Self::Tag(_) | Self::SecurityGroup(_) | Self::Other(_) => false,
        }
    }

    #[cfg(any(feature = "digitalocean", feature = "google", feature = "neon"))]
    pub(super) fn parse_network(text: String) -> Self { text.parse::<IpNet>().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).map_or(Self::Other(text), Self::Network) }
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
    pub(super) fn timestamp_text(&self) -> Option<String> {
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
    #[must_use]
    pub fn change(&self, capabilities: Capabilities) -> Change<'input> {
        let managed_administrator = matches!(self.origin, Origin::Restored { .. }) && capabilities.administrator == AdministratorSource::SecretStore;
        Change { capacity: Some(self.capacity), sources: self.sources.map(SourceChange::Replace), expires_at: self.expires_at, managed_administrator }
    }

    pub(super) fn refusal(&self, capabilities: Capabilities) -> Option<Refusal> {
        match self.origin {
            Origin::Empty { engine, .. } if !capabilities.engines.contains(&engine) => Some(Refusal::Unsupported("the provider does not run this engine")),
            Origin::Empty { administrator: Some(_), .. } if capabilities.administrator == AdministratorSource::Supplier =>
                Some(Refusal::Unsupported("the provider draws the login of the administrator")),
            Origin::Empty { .. } | Origin::Restored { .. } => self.change(capabilities).missing(None).refusal(capabilities),
        }
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change<'input> {
    pub capacity: Option<&'input Capacity> = None,
    pub sources: Option<SourceChange<'input>> = None,
    pub expires_at: Option<Timestamp> = None,
    pub managed_administrator: bool = false,
}

impl<'input> Change<'input> {
    pub(super) fn missing(&self, server: Option<&Server>) -> Missing<'input> {
        let held = server.and_then(|server| server.administrator.as_ref()).map(|administrator| administrator.password);
        Missing {
            capacity: self.capacity.filter(|desired| !server.and_then(|server| server.capacity.as_ref()).is_some_and(|current| current.satisfies(desired))),
            sources: self.sources.and_then(|change| change.missing(server.and_then(|server| server.sources.as_ref()))),
            expires_at: self.expires_at.filter(|desired| server.and_then(|server| server.expires_at).map(Timestamp::as_second) != Some(desired.as_second())),
            managed_administrator: self.managed_administrator && held != Some(AdministratorSource::SecretStore),
        }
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
    fn missing(self, current: Option<&BTreeSet<Source>>) -> Option<Cow<'input, BTreeSet<Source>>> {
        match (self, current) {
            (Self::Replace(desired), _) => (current != Some(desired)).then_some(Cow::Borrowed(desired)),
            (Self::Admit(source), Some(current)) => (!current.contains(source)).then(|| Cow::Owned(iter::chain(current, [source]).cloned().collect())),
            (Self::Withdraw(source), Some(current)) => current.contains(source).then(|| Cow::Owned(current.iter().filter(|held| *held != source).cloned().collect())),
            (Self::Admit(_) | Self::Withdraw(_), None) => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct Missing<'input> {
    pub capacity: Option<&'input Capacity>,
    pub sources: Option<Cow<'input, BTreeSet<Source>>>,
    pub expires_at: Option<Timestamp>,
    pub managed_administrator: bool,
}

impl Missing<'_> {
    pub(super) fn refusal(&self, capabilities: Capabilities) -> Option<Refusal> {
        let unsupported = [
            (self.managed_administrator && capabilities.administrator != AdministratorSource::SecretStore, "the provider keeps no password of an administrator in a secret store"),
            (self.sources.as_deref().is_some_and(BTreeSet::is_empty) && capabilities.firewall != Firewall::ShutWithoutSources, "the provider has no server that admits nobody. State who connects"),
            (self.capacity.is_some_and(|capacity| capacity.suspend_timeout.is_some()) && !capabilities.suspends, "the compute of the provider always runs"),
            (self.capacity.is_some_and(|capacity| capacity.storage_bytes.is_some()) && !capabilities.sizes_storage, "storage grows with the data"),
        ];
        unsupported.into_iter().find_map(|(is_stated, reason)| is_stated.then_some(Refusal::Unsupported(reason)))
    }
}

impl From<Change<'_>> for &'static str {
    fn from(change: Change<'_>) -> Self {
        let Change { capacity, sources, expires_at, managed_administrator } = change;
        let parts = [(CAPACITY, capacity.is_some()), (SOURCES, sources.is_some()), (EXPIRES_AT, expires_at.is_some()), (MANAGED_ADMINISTRATOR, managed_administrator)];
        parts.into_iter().find(|(_, is_part)| *is_part).map_or("server", |(name, _)| name)
    }
}
