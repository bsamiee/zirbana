use core::fmt;
#[cfg(any(feature = "digitalocean", feature = "google"))]
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use ipnet::IpNet;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Provider, ProviderError, Refusal, Resource, Standing, Supplier};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub engine: Engine,
    pub version: Option<String>,
    pub capacity: Option<Capacity>,
    pub state: Option<String>,
    pub role: Role,
    pub network: Option<String>,
    pub sources: Option<BTreeSet<Source>>,
    pub endpoints: Vec<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_name: Option<String>,
}

impl Server {
    #[must_use]
    pub fn runs(&self, engine: Engine, version: Option<&str>) -> bool {
        let is_within = |actual: &str, line: &str| actual == line || actual.strip_prefix(line).is_some_and(|rest| rest.starts_with(['.', '_']));
        self.engine == engine && version.is_none_or(|version| self.version.as_deref().is_some_and(|actual| is_within(actual, version)))
    }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    fn compare(found: &Observation<Self>, change: &Change<'_>, _: Provider) -> Standing {
        let is_reached = match change {
            Change::Resize(capacity) => found.observed.capacity.as_ref().is_some_and(|held| held.holds(capacity)),
            Change::Admit(sources) => found.observed.sources.as_ref() == Some(*sources),
        };
        match (is_reached, found.ready) {
            (true, true) => Standing::Settled,
            (true, false) => Standing::Underway,
            (false, true) => Standing::Differs,
            (false, false) => Standing::Refused(Refusal::State("it is not ready for a change")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Engine {
    #[display("PostgreSQL")]
    Postgres,
    Valkey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capacity {
    pub size: String,
    pub nodes: NonZero<u32>,
    pub storage_bytes: Option<NonZero<u64>>,
}

impl Capacity {
    #[must_use]
    pub fn holds(&self, wanted: &Self) -> bool {
        self.size == wanted.size && self.nodes == wanted.nodes && wanted.storage_bytes.is_none_or(|bytes| self.storage_bytes.is_some_and(|held| held >= bytes))
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn growth(&self, found: &Observation<Server>) -> Option<NonZero<u64>> { self.storage_bytes.filter(|bytes| Some(*bytes) > found.observed.capacity.as_ref().and_then(|held| held.storage_bytes)) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn observed(size: String, has_standby: bool, gibibytes: Option<impl TryInto<u64>>) -> Self {
        let storage_bytes = gibibytes.and_then(|held| NonZero::new(held.try_into().ok()?.checked_mul(bytesize::GIB)?));
        Self { size, nodes: if has_standby { const { NonZero::new(2).unwrap() } } else { NonZero::<u32>::MIN }, storage_bytes }
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} on {} nodes", self.size, self.nodes)?;
        self.storage_bytes.iter().try_for_each(|bytes| write!(formatter, " with {bytes} bytes"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Primary,
    Replica,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub role: Role,
    pub private: Option<bool>,
    pub tls: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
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

#[cfg(any(feature = "digitalocean", feature = "google"))]
impl Source {
    fn network(text: String) -> Self { text.parse::<IpNet>().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).map_or(Self::Other(text), Self::Network) }
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub name: &'input str,
    pub engine: Engine,
    pub version: Option<&'input str>,
    pub capacity: &'input Capacity,
    pub network: Option<&'input Network>,
    pub sources: &'input BTreeSet<Source>,
    pub administrator: Option<&'input Login>,
    pub restore: Option<Restore<'input>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_zone: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Login {
    pub user: String,
    pub password: SecretString,
}

#[derive(Debug, Clone, Copy)]
pub enum Restore<'input> {
    Backup { server: &'input str, backup: &'input str },
    Time { server: &'input str, at: Timestamp },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Change<'input> {
    Resize(&'input Capacity),
    Admit(&'input BTreeSet<Source>),
}

// --- [ACCESS]

#[async_trait]
pub trait Access: Supplier<Server> {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError>;

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError>;
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub login: Option<Login>,
    pub database: Option<String>,
    pub authority: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub id: String,
    pub created_at: Option<Timestamp>,
    pub bytes: Option<u64>,
    pub ready: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "google"))]
const fn postgres_endpoint(host: String, role: Role, private: Option<bool>) -> Endpoint { Endpoint { host, port: 5432, role, private, tls: None } }

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn gibibytes<Count>(provider: Provider, bytes: Option<NonZero<u64>>) -> Result<Option<Count>, ProviderError>
where Count: TryFrom<u64, Error: Into<Box<dyn core::error::Error + Send + Sync>>> {
    bytes.map(|bytes| bytes.get().div_ceil(bytesize::GIB).try_into()).transpose().map_err(ProviderError::sdk(provider, "represent the storage size in GiB"))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn is_standby(capacity: &Capacity, provider: Provider) -> Result<bool, ProviderError> {
    match capacity.nodes.get() {
        1 => Ok(false),
        2 => Ok(true),
        _ => Err(provider.refuse(capacity, Refusal::Unsupported("the provider keeps one standby at most"))),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn reachable(server: &Observation<Server>, provider: Provider, private: bool) -> Result<Endpoint, ProviderError> {
    let found = server.observed.endpoints.iter().find(|endpoint| endpoint.private.is_none_or(|held| held == private)).cloned();
    found.ok_or_else(|| provider.refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))
}

#[cfg(any(feature = "azure", feature = "google"))]
fn networks<'input>(sources: &'input BTreeSet<Source>, provider: Provider) -> Result<Vec<&'input IpNet>, ProviderError> {
    let of = |source: &'input Source| match source {
        Source::Network(network) => Ok(network),
        source => Err(provider.refuse(source, Refusal::Unsupported("the provider admits networks alone"))),
    };
    sources.iter().map(of).collect()
}
