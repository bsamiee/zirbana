use core::{fmt, future::ready, iter, net::Ipv4Addr, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::{StreamExt, future::join};
#[cfg(feature = "aws")]
use futures::{TryStreamExt, future::join_all};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
#[cfg(feature = "aws")]
use tokio::net::lookup_host;
use uuid::Uuid;
use zirbana_accounts::{Comparison, Deadline, Difference, Discovery, ObjectReference, Observation, Owner, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

#[cfg(feature = "digitalocean")]
use crate::pools::Pool;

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

pub const SOURCES: &str = "sources";

const CAPACITY: &str = "capacity";
const EXPIRES_AT: &str = "expiresAt";
const MANAGED_ADMINISTRATOR: &str = "managedAdministrator";

const EXPIRY: &str = "expires-at";

const VERSION_SEPARATORS: [char; 3] = ['.', '_', '-'];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVED]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdministratorSource {
    Caller,
    SecretStore,
    Supplier,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub administrator: AdministratorSource = AdministratorSource::Caller,
    pub admits_networks: bool = true,
    pub admits_nobody: bool = true,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub administrator: Option<String> = None,
    #[serde(default)]
    pub managed_administrator: bool = false,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp> = None,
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
    pub fn admits(&self, network: &IpNet) -> bool { self.sources.iter().flatten().any(|source| source.contains(network)) }

    #[must_use]
    pub fn endpoint(&self, route: Route<'_>) -> Option<&Endpoint> {
        let serving = |private: bool| self.endpoints.iter().find(|endpoint| endpoint.role == self.role && endpoint.private.is_none_or(|reported| reported == private));
        match route {
            Route::Public => serving(false),
            Route::Private => serving(true),
            Route::Host(name) if self.connection_name.as_deref() == Some(name) => serving(false).or_else(|| serving(true)),
            Route::Host(name) => self.endpoints.iter().find(|endpoint| endpoint.host.trim_end_matches('.').eq_ignore_ascii_case(name.trim_end_matches('.'))),
        }
    }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const MANAGED: &'static [&'static str] = &[CAPACITY, SOURCES, EXPIRES_AT, MANAGED_ADMINISTRATOR];

    fn compare(server: &Observation<Self>, change: &Change<'_>, _: Provider, capabilities: Capabilities) -> Comparison {
        let Self { capacity, sources, expires_at, managed_administrator, state, .. } = &server.observed;
        let missing = change.missing(&server.observed);
        let differences = [
            missing.capacity.map(|desired| Difference::new(CAPACITY, desired, capacity)),
            missing.sources.map(|desired| Difference::new(SOURCES, desired, sources)),
            missing.expires_at.map(|desired| Difference::new(EXPIRES_AT, desired, expires_at)),
            missing.managed_administrator.then(|| Difference::new(MANAGED_ADMINISTRATOR, true, managed_administrator)),
        ];
        let differences = differences.into_iter().flatten().collect::<Vec<_>>();
        let refusal = match (server.ready, &server.failure) {
            _ if *state == Some(State::Deleting) => Some(Refusal::State("it is being deleted")),
            _ if missing.managed_administrator && capabilities.administrator != AdministratorSource::SecretStore => Some(Refusal::Unsupported("managed administrator credentials")),
            (false, None) if !differences.is_empty() => Some(Refusal::State("it is not ready for a change")),
            (false, Some(_)) if differences.is_empty() => Some(Refusal::State("it has failed or is stopped")),
            _ => None,
        };
        Comparison { refusal, is_changing: server.is_pending(), differences }
    }

    fn removal(server: &Observation<Self>) -> SyncStatus { if server.observed.state == Some(State::Deleting) { SyncStatus::Progressing } else { SyncStatus::OutOfSync } }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String> = None,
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
    pub expires_at: Option<Timestamp> = None,
}

impl<'input> Request<'input> {
    #[must_use]
    pub fn change(&self, capabilities: Capabilities) -> Change<'input> {
        let managed_administrator = matches!(self.origin, Origin::Restored { .. }) && capabilities.administrator == AdministratorSource::SecretStore;
        Change { capacity: Some(self.capacity), sources: self.sources, expires_at: self.expires_at, managed_administrator }
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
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
    #[display("now")]
    Latest,
    #[display("backup {_0}")]
    Backup(String),
    #[display("{_0}")]
    Time(#[schemars(with = "String")] Timestamp),
}

impl Point {
    #[cfg(any(feature = "azure", feature = "digitalocean"))]
    fn timestamp_text(&self) -> Option<String> {
        match self {
            Self::Latest => None,
            Self::Backup(at) => Some(at.clone()),
            Self::Time(at) => Some(at.to_string()),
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change<'input> {
    pub capacity: Option<&'input Capacity> = None,
    pub sources: Option<&'input BTreeSet<Source>> = None,
    pub expires_at: Option<Timestamp> = None,
    pub managed_administrator: bool = false,
}

impl Change<'_> {
    fn missing(self, server: &Server) -> Self {
        Self {
            capacity: self.capacity.filter(|desired| !server.capacity.as_ref().is_some_and(|current| current.satisfies(desired))),
            sources: self.sources.filter(|desired| server.sources.as_ref() != Some(*desired)),
            expires_at: self.expires_at.filter(|desired| server.expires_at.map(Timestamp::as_second) != Some(desired.as_second())),
            managed_administrator: self.managed_administrator && !server.managed_administrator,
        }
    }
}

impl From<Change<'_>> for &'static str {
    fn from(change: Change<'_>) -> Self {
        let Change { capacity, sources, expires_at, managed_administrator } = change;
        let parts = [(CAPACITY, capacity.is_some()), (SOURCES, sources.is_some()), (EXPIRES_AT, expires_at.is_some()), (MANAGED_ADMINISTRATOR, managed_administrator)];
        parts.into_iter().find(|(_, is_part)| *is_part).map_or("server", |(name, _)| name)
    }
}

// --- [ACCESS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route<'input> {
    Public,
    Private,
    Host(&'input str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal<'input> {
    Administrator,
    Identity(&'input str),
}

#[async_trait]
pub trait Access: Supplier<Server> {
    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> { find_endpoint(self.list(), name).await }

    async fn connection(&self, server: &Observation<Server>, route: Route<'_>, principal: Option<Principal<'_>>) -> Result<Connection, ProviderError> {
        let endpoint = server.observed.endpoint(route).ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))?;
        let signing = async {
            match principal {
                Some(principal) => self.login(server, endpoint, principal).await,
                None => Ok(None),
            }
        };
        let (login, trust) = join(signing, self.trust(server)).await;
        Ok(Connection { endpoint: endpoint.clone(), login: login?, trust: trust? })
    }

    async fn login(&self, server: &Observation<Server>, endpoint: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError>;

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError>;

    async fn reset_administrator(&self, server: &Observation<Server>, _: &Login, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&server.identity.id, Refusal::Unsupported("administrator password reset")))
    }

    #[cfg(feature = "digitalocean")]
    fn pools(&self) -> Option<&dyn Supplier<Pool>> { None }

    #[cfg(feature = "digitalocean")]
    async fn list_pools(&self, _: &str) -> Result<Vec<Observation<Pool>>, ProviderError> { Ok(Vec::new()) }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError>;

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError>;

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError>;
}

impl dyn Access + '_ {
    pub async fn issue_administrator(&self, reference: &ObjectReference, route: Route<'_>, password: &SecretString, request: Uuid, within: Duration) -> Result<Connection, ProviderError> {
        let (servers, deadline) = (self as &dyn Supplier<Server>, Deadline::after(within));
        let change = Change { managed_administrator: self.capabilities().administrator == AdministratorSource::SecretStore, .. };
        let server = servers.settle(reference, &change, request, deadline.left()).await?;
        let user = server.observed.administrator.clone().ok_or_else(|| self.provider().refuse(&reference.identity.id, Refusal::State("it names no administrator")))?;
        let login = Login { user, password: password.clone() };
        match self.capabilities().administrator {
            AdministratorSource::SecretStore => (),
            AdministratorSource::Caller | AdministratorSource::Supplier => self.reset_administrator(&server, &login, request, deadline.left()).await?,
        }
        let connection = self.connection(&server, route, Some(Principal::Administrator)).await?;
        Ok(Connection { login: connection.login.or(Some(login)), ..connection })
    }
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub login: Option<Login>,
    pub trust: Trust,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    Authority(String),
    PublicRoots,
    Unknown,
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

async fn find_endpoint(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let answers = discovery.filter(|answer| ready(answer.as_ref().map_or(true, |server| server.observed.endpoint(Route::Host(name)).is_some())));
    let (servers, failures): (Vec<_>, Vec<_>) = answers.collect::<Vec<_>>().await.into_iter().partition_result();
    servers.into_iter().next().map(Ok).or_else(|| failures.into_iter().next().map(Err)).transpose()
}

#[cfg(feature = "aws")]
async fn find_alias(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let addresses = async |host: &str| lookup_host((host, 0)).await.map_or_else(|_| BTreeSet::new(), |addresses| addresses.map(|address| address.ip()).collect::<BTreeSet<_>>());
    let named = &addresses(name).await;
    let leads_here = async |server: &Observation<Server>| {
        let hosts = server.observed.endpoints.iter().map(|endpoint| addresses(&endpoint.host));
        join_all(hosts).await.iter().any(|host| !host.is_disjoint(named))
    };
    let servers = if named.is_empty() { Vec::new() } else { discovery.try_collect::<Vec<_>>().await? };
    let answers = join_all(servers.iter().map(leads_here)).await;
    Ok(servers.into_iter().zip(answers).find(|(_, is_named)| *is_named).map(|(server, _)| server))
}

pub(crate) fn major_version(name: &str) -> Option<NonZero<u16>> { name.split(VERSION_SEPARATORS).next()?.parse().ok() }

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn marks(owner: Uuid, expires_at: Option<Timestamp>) -> impl Iterator<Item = (&'static str, String)> {
    iter::chain([(Owner::KEY, owner.to_string())], expires_at.map(|at| (EXPIRY, at.as_second().to_string())))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn expiry(mark: &str) -> Option<Timestamp> { Timestamp::from_second(mark.parse().ok()?).ok() }

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
fn access_rules<Rule, Rules>(sources: &BTreeSet<Source>, provider: Provider, requirement: &'static str, encode: impl Fn(&Source) -> Option<Rule>) -> Result<Rules, ProviderError>
where Rules: FromIterator<Rule> {
    sources.iter().map(|source| encode(source).ok_or_else(|| provider.refuse(source, Refusal::Unsupported(requirement)))).collect()
}
