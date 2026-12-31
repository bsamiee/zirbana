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
    pub nodes: Option<NonZero<u32>> = None,
    pub storage_bytes: Option<NonZero<u64>> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_timeout: Option<SuspendTimeout> = None,
}

impl Capacity {
    fn lacking(&self, current: Option<&Self>) -> Option<Self> {
        let Some(current) = current else { return Some(self.clone()) };
        let nodes = self.nodes.filter(|nodes| current.nodes != Some(*nodes));
        let storage_bytes = self.storage_bytes.filter(|bytes| current.storage_bytes < Some(*bytes));
        let is_sized = self.size.eq_ignore_ascii_case(&current.size) && self.suspend_timeout.is_none_or(|timeout| current.suspend_timeout == Some(timeout));
        (!is_sized || nodes.is_some() || storage_bytes.is_some()).then(|| Self { nodes, storage_bytes, ..self.clone() })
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
    pub network: Option<&'input Network> = None,
    pub sources: Option<&'input BTreeSet<Source>> = None,
    pub expires_at: Option<Timestamp> = None,
}

impl<'input> Request<'input> {
    pub fn change(&self) -> Change<'input> { Change { capacity: Some(self.capacity), sources: self.sources.map(SourceChange::Replace), expires_at: self.expires_at, .. } }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change<'input> {
    pub capacity: Option<&'input Capacity> = None,
    pub sources: Option<SourceChange<'input>> = None,
    pub expires_at: Option<Timestamp> = None,
    pub administrator: Option<AdministratorSource> = None,
}

impl<'input> Change<'input> {
    pub fn lacking(&self, server: Option<&Server>) -> Vec<Setting<'input>> {
        let (capacity, admitted) = (server.and_then(|server| server.capacity.as_ref()), server.and_then(|server| server.sources.as_ref()));
        let end = server.and_then(|server| server.expires_at).map(Timestamp::as_second);
        let holder = server.and_then(|server| server.administrator.as_ref()).map(|administrator| administrator.password);
        let settings = [
            self.expires_at.filter(|at| end != Some(at.as_second())).map(Setting::ExpiresAt),
            self.sources.and_then(|change| change.outcome(admitted)).filter(|desired| Some(&**desired) != admitted).map(Setting::Sources),
            self.capacity.and_then(|desired| desired.lacking(capacity)).map(Setting::Capacity),
            self.administrator.filter(|desired| holder.is_some_and(|holder| holder != *desired)).map(Setting::Administrator),
        ];
        settings.into_iter().flatten().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceChange<'input> {
    Replace(&'input BTreeSet<Source>),
    Adjust { admit: &'input BTreeSet<Source>, withdraw: &'input BTreeSet<Source> },
}

impl<'input> SourceChange<'input> {
    fn outcome(self, admitted: Option<&BTreeSet<Source>>) -> Option<Cow<'input, BTreeSet<Source>>> {
        match self {
            Self::Replace(desired) => Some(Cow::Borrowed(desired)),
            Self::Adjust { admit, withdraw } => admitted.map(|admitted| Cow::Owned(&(admitted | admit) - withdraw)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, strum::IntoStaticStr, strum::VariantNames)]
#[serde(untagged)]
#[strum(serialize_all = "camelCase")]
pub enum Setting<'input> {
    ExpiresAt(Timestamp),
    Sources(Cow<'input, BTreeSet<Source>>),
    Capacity(Capacity),
    Administrator(AdministratorSource),
}

impl Setting<'_> {
    pub(super) fn refusal(&self, capabilities: Capabilities) -> Option<Refusal> {
        let reason = match self {
            Self::Sources(sources) if sources.is_empty() && capabilities.firewall != Firewall::ShutWithoutSources => "the provider has no server that admits nobody. State who connects",
            Self::Sources(sources) if capabilities.opens_alone && sources.len() > 1 && sources.contains(&Source::EVERYONE) => "where every address is admitted, the provider has no other rule",
            Self::Capacity(Capacity { nodes, .. }) if *nodes > Some(capabilities.most_nodes) => "the provider runs no server on that many nodes",
            Self::Capacity(Capacity { suspend_timeout: Some(_), .. }) if !capabilities.suspends => "the compute of the provider always runs",
            Self::Capacity(Capacity { storage_bytes: Some(_), .. }) if !capabilities.sizes_storage => "storage grows with the data",
            Self::Administrator(holder) if *holder != capabilities.administrator => "the password of an administrator is held elsewhere at the provider",
            Self::ExpiresAt(_) | Self::Sources(_) | Self::Capacity(_) | Self::Administrator(_) => return None,
        };
        Some(Refusal::Unsupported(reason))
    }
}
