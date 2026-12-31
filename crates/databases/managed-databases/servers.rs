use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use ipnet::IpNet;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use url::Host;
use zirbana_accounts::{Comparison, Condition, Difference, Observation, Provider, ProviderError, Refusal, Resource};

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
    pub const EXPIRY: &str = "expires-at";

    pub fn major(&self) -> Option<NonZero<u16>> { self.version.as_deref().and_then(major_version) }

    pub fn runs(&self, engine: Engine) -> bool { self.engine == Software::Known(engine) }

    pub fn admits(&self, network: &IpNet) -> bool { self.sources.iter().flatten().any(|source| source.contains(network)) }

    pub fn endpoint(&self, route: Route<'_>) -> Option<&Endpoint> { self.reached(route).find(|endpoint| !endpoint.pooled) }

    pub fn pooler(&self, route: Route<'_>) -> Option<&Endpoint> { self.reached(route).find(|endpoint| endpoint.pooled) }

    pub(crate) fn reached(&self, route: Route<'_>) -> impl Iterator<Item = &Endpoint> {
        self.endpoints.iter().filter(move |endpoint| endpoint.is_on(route) && (endpoint.role == self.role || matches!(route, Route::Host(_))))
    }
}

impl Resource for Server {
    type Request<'input> = Request<'input>;
    type Change<'input> = Change<'input>;
    type Capabilities = Capabilities;

    const KIND: &'static str = "database server";
    const MANAGED: &'static [&'static str] = <Setting<'static> as strum::VariantNames>::VARIANTS;

    fn review(request: &Request<'_>, provider: Provider, capabilities: Capabilities) -> Result<(), ProviderError> {
        let refusal = match request.origin {
            Origin::Empty { engine, .. } if !capabilities.engines.contains(&engine) => Some(Refusal::Unsupported("the provider does not run this engine")),
            Origin::Empty { administrator: Some(_), .. } if capabilities.administrator == AdministratorSource::Supplier =>
                Some(Refusal::Unsupported("the provider draws the login of the administrator")),
            Origin::Empty { .. } | Origin::Restored { .. } => request.change().lacking(None).iter().find_map(|setting| setting.refusal(capabilities)),
        };
        refusal.map_or(Ok(()), |refusal| Err(provider.refuse(request.name, refusal)))
    }

    fn completion<'input>(request: &Self::Request<'input>) -> Option<Self::Change<'input>> { Some(request.change()) }

    fn compare(server: &Observation<Self>, change: &Change<'_>, capabilities: Capabilities) -> Comparison {
        let (lacking, observed) = (change.lacking(Some(&server.observed)), json!(server.observed));
        let differences = lacking.iter().map(|setting| {
            let field = <&str>::from(setting);
            Difference::new(field, setting, observed.get(field))
        });
        let refusal = match &server.condition {
            Condition::Leaving => Some(Refusal::State("it is being deleted")),
            Condition::Failed(_) if lacking.is_empty() => Some(Refusal::State("it has failed or is stopped")),
            Condition::Ready if server.observed.sources.is_none() && matches!(change.sources, Some(SourceChange::Adjust { .. })) => Some(Refusal::State("its supplier does not say who reaches it")),
            Condition::Ready | Condition::Pending | Condition::Failed(_) => lacking.iter().find_map(|setting| setting.refusal(capabilities)),
        };
        Comparison { refusal, is_changing: server.is_pending(), differences: differences.collect() }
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

impl Endpoint {
    pub(crate) fn is_on(&self, route: Route<'_>) -> bool {
        match route {
            Route::Public => self.private != Some(true),
            Route::Private => self.private != Some(false),
            Route::Host(name) => self.host.to_string().trim_end_matches('.').eq_ignore_ascii_case(name.trim_end_matches('.')),
        }
    }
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
pub use orders::{AdministratorSource, Capabilities, Capacity, Change, Engine, Firewall, Login, Network, Origin, Point, Request, Setting, Source, SourceChange, SuspendTimeout};
