use core::{fmt, net::Ipv4Addr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use ipnet::{IpNet, Ipv4Net};
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, Provider, ProviderError, Refusal, Resource, Standing, Supplier};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(feature = "google")]
mod google;

// --- [VALUES] --------------------------------------------------------------------------

const VERSION_SEPARATORS: [char; 3] = ['.', '_', '-'];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    #[serde(default)]
    pub managed_administrator: bool = false,
}

impl Server {
    #[must_use]
    pub fn major(&self) -> Option<NonZero<u16>> { self.version.as_deref().and_then(major_version) }

    #[must_use]
    pub fn runs(&self, engine: Engine, version: Option<&str>) -> bool {
        let is_within = |actual: &str, line: &str| actual == line || actual.strip_prefix(line).is_some_and(|rest| rest.starts_with(VERSION_SEPARATORS));
        self.engine == Software::Known(engine) && version.is_none_or(|version| self.version.as_deref().is_some_and(|actual| is_within(actual, version)))
    }

    #[must_use]
    pub fn admits(&self, network: &IpNet) -> bool { self.sources.iter().flatten().any(|source| matches!(source, Source::Network(held) if held.contains(network))) }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;

    const MANAGED: &'static [&'static str] = <Change<'static> as strum::VariantNames>::VARIANTS;

    fn compare(found: &Observation<Self>, change: &Change<'_>, provider: Provider) -> Standing {
        let Self { capacity, sources, state, .. } = &found.observed;
        let is_reached = match change {
            Change::Resize(wanted) => capacity.as_ref().is_some_and(|held| held.satisfies(wanted)),
            Change::Admit(wanted) => sources.as_ref() == Some(*wanted),
            Change::ManageAdministrator => found.observed.managed_administrator,
        };
        match (is_reached, found.ready, &found.failure) {
            _ if *state == Some(State::Deleting) => Standing::Refused(Refusal::State("it is being deleted")),
            _ if *change == Change::ManageAdministrator && provider != Provider::Aws => Standing::Refused(Refusal::Unsupported("managed administrator credentials")),
            (true, true, _) => Standing::Settled,
            (true, false, None) => Standing::Underway,
            (true, false, Some(_)) => Standing::Refused(Refusal::State("it has failed or is stopped")),
            (false, false, None) => Standing::Refused(Refusal::State("it is not ready for a change")),
            (false, ..) => Standing::Differs,
        }
    }

    fn removal(found: &Observation<Self>) -> Standing { if found.observed.state == Some(State::Deleting) { Standing::Underway } else { Standing::Differs } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Deleting,
    #[serde(untagged)]
    Native(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Software {
    Known(Engine),
    Other(String),
}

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
}

impl Capacity {
    #[must_use]
    pub fn satisfies(&self, wanted: &Self) -> bool {
        self.size.eq_ignore_ascii_case(&wanted.size) && (wanted.nodes.is_none() || self.nodes == wanted.nodes) && self.storage_bytes >= wanted.storage_bytes
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn increased_storage(&self, held: Option<&Self>) -> Option<NonZero<u64>> { self.storage_bytes.filter(|bytes| Some(*bytes) > held.and_then(|held| held.storage_bytes)) }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn resize_settings<Count>(&self, held: Option<&Self>, provider: Provider) -> Result<(Option<bool>, Option<Count>), ProviderError>
    where Count: TryFrom<u64, Error: Into<Box<dyn core::error::Error + Send + Sync>>> {
        let has_standby = match self.nodes.filter(|nodes| held.and_then(|held| held.nodes) != Some(*nodes)).map(NonZero::get) {
            None => Ok(None),
            Some(nodes @ 1..=2) => Ok(Some(nodes == 2)),
            Some(_) => Err(provider.refuse(self, Refusal::Unsupported("the provider keeps one standby at most"))),
        }?;
        Ok((has_standby, self.increased_storage(held).map(|bytes| provider.gibibytes(bytes)).transpose()?))
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn from_gibibytes(size: String, has_standby: bool, gibibytes: Option<impl TryInto<u64>>) -> Self {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Primary,
    Replica,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub role: Role,
    pub private: Option<bool>,
    pub tls: Option<bool> = None,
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

    #[cfg(any(feature = "digitalocean", feature = "google"))]
    fn parse_network(text: String) -> Self { text.parse::<IpNet>().or_else(|_| text.parse::<core::net::IpAddr>().map(IpNet::from)).map_or(Self::Other(text), Self::Network) }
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

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
impl Request<'_> {
    fn require_postgres(&self, provider: Provider) -> Result<(), ProviderError> {
        (self.engine == Engine::Postgres).ok_or_else(|| provider.refuse(self.engine, Refusal::Unsupported("the provider runs PostgreSQL alone")))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Origin<'input> {
    Empty { version: Option<&'input str>, administrator: Option<&'input Login> },
    Restored { server: &'input str, point: &'input Point },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Point {
    #[display("backup {_0}")]
    Backup(String),
    #[display("{_0}")]
    Time(#[schemars(with = "String")] Timestamp),
}

impl Point {
    #[cfg(any(feature = "azure", feature = "digitalocean"))]
    fn timestamp_text(&self) -> String {
        match self {
            Self::Backup(at) => at.clone(),
            Self::Time(at) => at.to_string(),
        }
    }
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
    #[strum(serialize = "managedAdministrator")]
    ManageAdministrator,
}

// --- [ACCESS]

#[async_trait]
pub trait Access: Supplier<Server> {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let Server { endpoints, role, engine, .. } = &server.observed;
        let endpoint = endpoints
            .iter()
            .find(|endpoint| endpoint.role == *role && endpoint.private.is_none_or(|reported| reported == private))
            .ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))?;
        let database = (*engine == Software::Known(Engine::Postgres)).then(|| "postgres".to_owned());
        self.sign_in(server, Connection { endpoint: endpoint.clone(), database, .. }).await
    }

    async fn sign_in(&self, _: &Observation<Server>, connection: Connection) -> Result<Connection, ProviderError> { Ok(connection) }

    async fn reset_administrator(&self, server: &Observation<Server>, _: &Login, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        Err(self.provider().refuse(&server.identity.id, Refusal::Unsupported("administrator password reset")))
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError>;
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub login: Option<Login> = None,
    pub database: Option<String> = None,
    pub authority: Option<String> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub id: String,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
    pub bytes: Option<u64>,
    pub ready: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn major_version(name: &str) -> Option<NonZero<u16>> { name.split(VERSION_SEPARATORS).next()?.parse().ok() }

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn access_rules<Rule, Rules>(sources: &BTreeSet<Source>, provider: Provider, requirement: &'static str, encode: impl Fn(&Source) -> Option<Rule>) -> Result<Rules, ProviderError>
where Rules: FromIterator<Rule> {
    sources.iter().map(|source| encode(source).ok_or_else(|| provider.refuse(source, Refusal::Unsupported(requirement)))).collect()
}
