use core::fmt;
#[cfg(any(feature = "digitalocean", feature = "google"))]
use core::net::IpAddr;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use ipnet::{IpNet, Ipv4Net};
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
    pub engine: Software,
    pub version: Option<String>,
    pub capacity: Option<Capacity>,
    pub state: Option<State>,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String> = None,
    pub network: Option<String>,
    pub sources: Option<BTreeSet<Source>>,
    pub endpoints: Vec<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_name: Option<String> = None,
}

impl Server {
    #[must_use]
    pub fn runs(&self, engine: Engine, version: Option<&str>) -> bool {
        let is_within = |actual: &str, line: &str| actual == line || actual.strip_prefix(line).is_some_and(|rest| rest.starts_with(['.', '_']));
        self.engine == Software::Known(engine) && version.is_none_or(|version| self.version.as_deref().is_some_and(|actual| is_within(actual, version)))
    }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, _: Provider) -> Standing {
        let Self { capacity, sources, state, .. } = &found.observed;
        let is_reached = match change {
            Change::Resize(wanted) => capacity.as_ref().is_some_and(|held| held.holds(wanted)),
            Change::Admit(wanted) => sources.as_ref() == Some(*wanted),
        };
        match (is_reached, found.ready, &found.failure) {
            _ if *state == Some(State::Deleting) => Standing::Refused(Refusal::State("it is being deleted")),
            (true, true, _) => Standing::Settled,
            (true, false, None) => Standing::Underway,
            (true, false, Some(_)) => Standing::Refused(Refusal::State("it has failed or is stopped")),
            (false, false, None) => Standing::Refused(Refusal::State("it is not ready for a change")),
            (false, ..) => Standing::Differs,
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { if found.observed.state == Some(State::Deleting) { Standing::Underway } else { Standing::Differs } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Deleting,
    #[serde(untagged)]
    Native(String),
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean"))]
struct States {
    ready: &'static [&'static str],
    ended: &'static [&'static str],
    deleting: &'static [&'static str],
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean"))]
impl States {
    fn read(&self, status: Option<&str>) -> (Option<State>, bool, Option<String>) {
        let is_among = |states: &[&str]| status.is_some_and(|status| states.contains(&status));
        let state = status.map(|native| if is_among(self.deleting) { State::Deleting } else { State::Native(native.to_owned()) });
        (state, is_among(self.ready), status.filter(|_| is_among(self.ended)).map(|native| format!("the server is {native}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(untagged)]
pub enum Software {
    Known(Engine),
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Engine {
    #[display("PostgreSQL")]
    Postgres,
    Valkey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capacity {
    pub size: String,
    pub nodes: Option<NonZero<u32>>,
    pub storage_bytes: Option<NonZero<u64>>,
}

impl Capacity {
    #[must_use]
    pub fn holds(&self, wanted: &Self) -> bool { self.size.eq_ignore_ascii_case(&wanted.size) && (wanted.nodes.is_none() || self.nodes == wanted.nodes) && self.storage_bytes >= wanted.storage_bytes }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn growth(&self, found: &Observation<Server>) -> Option<NonZero<u64>> { self.storage_bytes.filter(|bytes| Some(*bytes) > found.observed.capacity.as_ref().and_then(|held| held.storage_bytes)) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn observed(size: String, has_standby: bool, gibibytes: Option<impl TryInto<u64>>) -> Self {
        let storage_bytes = gibibytes.and_then(|held| NonZero::new(held.try_into().ok()?.checked_mul(bytesize::GIB)?));
        Self { size, nodes: NonZero::new(1 + u32::from(has_standby)), storage_bytes }
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.size)?;
        self.nodes.iter().try_for_each(|nodes| write!(formatter, " on {nodes} nodes"))?;
        self.storage_bytes.iter().try_for_each(|bytes| write!(formatter, " with {}", ByteSize(bytes.get())))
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
    pub tls: Option<bool> = None,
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

impl Source {
    pub const EVERYONE: Self = Self::Network(IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::UNSPECIFIED, 0)));

    #[must_use]
    pub fn is_everyone(&self) -> bool { matches!(self, Self::Network(network) if network.prefix_len() == 0) }

    #[cfg(any(feature = "digitalocean", feature = "google"))]
    fn network(text: String) -> Self { text.parse::<IpNet>().or_else(|_| text.parse::<IpAddr>().map(IpNet::from)).map_or(Self::Other(text), Self::Network) }
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
pub struct Request<'input> {
    pub name: &'input str,
    pub engine: Engine,
    pub origin: Origin<'input>,
    pub capacity: &'input Capacity,
    pub network: Option<&'input Network>,
    pub sources: Option<&'input BTreeSet<Source>>,
}

#[derive(Debug, Clone, Copy)]
pub enum Origin<'input> {
    Empty { version: Option<&'input str>, administrator: Option<&'input Login> },
    Backup { server: &'input str, backup: &'input str },
    Time { server: &'input str, at: Timestamp },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, strum::IntoStaticStr, strum::VariantNames)]
#[serde(rename_all = "camelCase")]
pub enum Change<'input> {
    #[strum(serialize = "capacity")]
    Resize(&'input Capacity),
    #[strum(serialize = "sources")]
    Admit(&'input BTreeSet<Source>),
}

// --- [ACCESS]

#[async_trait]
pub trait Access: Supplier<Server> {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError>;

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError>;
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

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn check_engine(request: &Request<'_>, provider: Provider) -> Result<(), ProviderError> {
    (request.engine == Engine::Postgres).ok_or_else(|| provider.refuse(request.engine, Refusal::Unsupported("the provider runs PostgreSQL alone")))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn has_standby(capacity: &Capacity, provider: Provider) -> Result<Option<bool>, ProviderError> {
    match capacity.nodes.map(NonZero::get) {
        None => Ok(None),
        Some(nodes @ 1..=2) => Ok(Some(nodes == 2)),
        Some(_) => Err(provider.refuse(capacity, Refusal::Unsupported("the provider keeps one standby at most"))),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn reachable(server: &Observation<Server>, provider: Provider, private: bool) -> Result<Endpoint, ProviderError> {
    let found = server.observed.endpoints.iter().find(|endpoint| endpoint.private.is_none_or(|held| held == private)).cloned();
    found.ok_or_else(|| provider.refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))
}

#[cfg(feature = "google")]
fn networks<'input>(sources: &'input BTreeSet<Source>, provider: Provider) -> Result<Vec<&'input IpNet>, ProviderError> {
    let of = |source: &'input Source| match source {
        Source::Network(network) => Ok(network),
        source => Err(provider.refuse(source, Refusal::Unsupported("the provider admits networks alone"))),
    };
    sources.iter().map(of).collect()
}
