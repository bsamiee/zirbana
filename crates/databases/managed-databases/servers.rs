use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use ipnet::IpNet;
use jiff::Timestamp;
use serde::{Deserialize, Serialize, Serializer};
use url::Host;
use zirbana_accounts::{Comparison, Difference, Observation, Provider, Refusal, Resource, SyncStatus};

use self::orders::{CAPACITY, EXPIRES_AT, MANAGED_ADMINISTRATOR};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
mod connections;
mod copying;
#[cfg(feature = "digitalocean")]
pub(crate) mod digitalocean;
#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "neon"))]
mod encoding;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "neon")]
pub(crate) mod neon;
mod orders;
#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "neon"))]
mod tags;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub engine: Software,
    pub version: Option<String>,
    pub capacity: Option<Capacity>,
    pub state: Option<State>,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String> = None,
    pub network: Option<Network>,
    pub sources: Option<BTreeSet<Source>>,
    pub endpoints: Vec<Endpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub administrator: Option<AdministratorLogin> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp> = None,
}

impl Server {
    #[must_use]
    pub fn major(&self) -> Option<NonZero<u16>> { self.version.as_deref().and_then(major_version) }

    #[must_use]
    pub fn runs(&self, engine: Engine) -> bool { self.engine == Software::Known(engine) }

    #[must_use]
    pub fn admits(&self, network: &IpNet) -> bool { self.sources.iter().flatten().any(|source| source.contains(network)) }

    #[must_use]
    pub fn endpoint(&self, route: Route<'_>) -> Option<&Endpoint> { self.reached(route, false) }

    #[must_use]
    pub fn pooler(&self, route: Route<'_>) -> Option<&Endpoint> { self.reached(route, true) }

    fn reached(&self, route: Route<'_>, pooled: bool) -> Option<&Endpoint> {
        self.endpoints.iter().filter(|endpoint| endpoint.pooled == pooled).find(|endpoint| match route {
            Route::Public => endpoint.role == self.role && endpoint.private != Some(true),
            Route::Private => endpoint.role == self.role && endpoint.private != Some(false),
            Route::Host(name) => endpoint.host.to_string().trim_end_matches('.').eq_ignore_ascii_case(name.trim_end_matches('.')),
        })
    }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "database server";
    const MANAGED: &'static [&'static str] = &[CAPACITY, SOURCES, EXPIRES_AT, MANAGED_ADMINISTRATOR];

    fn compare(server: &Observation<Self>, change: &Change<'_>, _: Provider, capabilities: Capabilities) -> Comparison {
        let Self { capacity, sources, expires_at, administrator, state, .. } = &server.observed;
        let missing = change.missing(Some(&server.observed));
        let is_unknown = server.ready && sources.is_none() && matches!(change.sources, Some(SourceChange::Admit(_) | SourceChange::Withdraw(_)));
        let differences = [
            missing.capacity.map(|desired| Difference::new(CAPACITY, desired, capacity)),
            missing.sources.as_ref().map(|desired| Difference::new(SOURCES, desired, sources)),
            missing.expires_at.map(|desired| Difference::new(EXPIRES_AT, desired, expires_at)),
            missing.managed_administrator.then(|| Difference::new(MANAGED_ADMINISTRATOR, AdministratorSource::SecretStore, administrator.as_ref().map(|administrator| administrator.password))),
        ];
        let differences = differences.into_iter().flatten().collect::<Vec<_>>();
        let refusal = match &server.failure {
            _ if *state == Some(State::Deleting) => Some(Refusal::State("it is being deleted")),
            Some(_) if differences.is_empty() => Some(Refusal::State("it has failed or is stopped")),
            _ if is_unknown => Some(Refusal::State("its supplier does not say who reaches it")),
            Some(_) | None => missing.refusal(capabilities),
        };
        Comparison { refusal, is_changing: server.is_pending(), differences }
    }

    fn removal(server: &Observation<Self>) -> SyncStatus { if server.observed.state == Some(State::Deleting) { SyncStatus::Progressing } else { SyncStatus::OutOfSync } }
}

// --- [PARTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Software {
    Known(Engine),
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Deleting,
    #[serde(untagged)]
    Native(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Primary,
    Replica,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdministratorLogin {
    pub user: String,
    pub database: String,
    pub password: AdministratorSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    #[serde(serialize_with = "serialize_text")]
    #[schemars(with = "String")]
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub role: Role,
    pub private: Option<bool>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub pooled: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route<'input> {
    Public,
    Private,
    Host(&'input str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn serialize_text<S: Serializer>(value: &impl fmt::Display, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(value) }

pub(crate) fn major_version(name: &str) -> Option<NonZero<u16>> { name.split(['.', '_', '-']).next()?.parse().ok() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connections::{Access, Administrator, Connection, Principal, Trust};
pub use copying::{Backup, Billing, CopyMethod, Copying};
pub use orders::{AdministratorSource, Capabilities, Capacity, Change, Engine, Firewall, Login, Network, Origin, Point, Request, SOURCES, Source, SourceChange, SuspendTimeout};
