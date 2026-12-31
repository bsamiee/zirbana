use core::{fmt, iter, num::NonZero};
use std::collections::BTreeSet;

use ipnet::IpNet;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use url::Host;
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Refusal, Resource};

// --- [MODULES] -------------------------------------------------------------------------

mod copying;
mod orders;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub engine: Software,
    pub version: Option<String>,
    pub capacity: Option<Capacity>,
    pub state: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub retention: Option<SignedDuration> = None,
}

impl Server {
    pub fn major(&self) -> Option<NonZero<u16>> { self.version.as_deref().and_then(major_version) }

    pub fn runs(&self, engine: Engine) -> bool { self.engine == Software::Known(engine) }

    pub fn admits(&self, network: &IpNet) -> bool { self.sources.iter().flatten().any(|source| source.contains(network)) }

    pub fn endpoint(&self, route: Route<'_>) -> Option<&Endpoint> { self.reached(route, false) }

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
    const MANAGED: &'static [&'static str] = &["capacity", "sources", "expiresAt", "managedAdministrator"];

    fn compare(server: &Observation<Self>, change: &Change<'_>, capabilities: Capabilities) -> Comparison {
        let Self { capacity, sources, expires_at, administrator, .. } = &server.observed;
        let missing = change.missing(Some(&server.observed));
        let changes = [
            missing.capacity.as_ref().map(|_| (json!(change.capacity), json!(capacity))),
            missing.sources.as_ref().map(|desired| (json!(desired), json!(sources))),
            missing.expires_at.map(|desired| (json!(desired), json!(expires_at))),
            missing.managed_administrator.then(|| (json!(AdministratorSource::SecretStore), json!(administrator.as_ref().map(|administrator| administrator.password)))),
        ];
        let differences = iter::zip(Self::MANAGED, changes).filter_map(|(field, change)| change.map(|(desired, observed)| Difference { field: (*field).into(), desired, observed }));
        let differences = differences.collect::<Vec<_>>();
        let refusal = match &server.condition {
            Condition::Leaving => Some(Refusal::State("it is being deleted")),
            Condition::Failed(_) if differences.is_empty() => Some(Refusal::State("it has failed or is stopped")),
            Condition::Ready if sources.is_none() && matches!(change.sources, Some(SourceChange::Admit(_) | SourceChange::Withdraw(_))) =>
                Some(Refusal::State("its supplier does not say who reaches it")),
            Condition::Ready | Condition::Pending | Condition::Failed(_) => missing.refusal(capabilities),
        };
        Comparison { refusal, is_changing: server.is_pending(), differences }
    }
}

// --- [PARTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Software {
    Known(Engine),
    Other(String),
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

pub use copying::{Backup, Billing, CopyMethod, Copying};
pub(crate) use orders::Missing;
pub use orders::{AdministratorSource, Capabilities, Capacity, Change, Engine, Firewall, Login, Network, Origin, Point, Request, Source, SourceChange, SuspendTimeout};
