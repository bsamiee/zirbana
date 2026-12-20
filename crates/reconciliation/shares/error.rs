use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_document::catalog::Member;
use zirbana_document::error::Refusal;
use zirbana_document::measure::Days;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("connection to port {port}")]
    Probe { port: NonZero<u16> },
    #[display("PostgreSQL's session of `{role}` on database `{database}`")]
    Postgres { role: String, database: String },
    #[display("Redis's `{command}` of user `{user}`")]
    Redis { user: String, command: &'static str },
    #[display("SeaweedFS's `{action}` of `{share}`")]
    Seaweedfs { action: &'static str, share: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "snake_case")]
pub enum PostgresObject {
    Role,
    Database,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ShareFailure {
    #[error("{}", _0.iter().format("\n"))]
    Independent(NEVec<Self>),
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("`PGOPTIONS` is set, whose settings every connection of a share procedure would send")]
    Options,
    #[error("{member} serves no share")]
    Unshared { member: Member },
    #[error("the store keeps no loopback port for port {port} of `{instance}`")]
    Unported { instance: Name, port: NonZero<u16> },
    #[error("the store's record of `{instance}` holds no {word}")]
    Unkept { instance: Name, word: Generated },
    #[error("the store's record of `{instance}` holds no {word} of `{share}`")]
    Keyless { instance: Name, share: String, word: Generated },
    #[error("PostgreSQL {kind} `{name}` exists without this project’s ownership")]
    Occupied { kind: PostgresObject, name: String },
    #[error("PostgreSQL configuration for `{database}` failed: {reason}")]
    DatabaseConfiguration { database: String, reason: String },
    #[error("cluster {found} differs from recorded cluster {expected} for PostgreSQL server `{server}`")]
    ClusterMismatch { server: String, expected: u64, found: u64 },
    #[error("postgresql.auto.conf on `{server}` overrides {}", settings.iter().format(", "))]
    ConfigurationOverrides { server: String, settings: NEVec<String> },
    #[error("PostgreSQL server `{server}` cannot configure {}", settings.iter().format(", "))]
    UnavailableSettings { server: String, settings: NEVec<String> },
    #[error("database {database} requires structure.allow for {}", hazards.iter().format(", "))]
    SchemaHazards { database: String, hazards: NEVec<crate::postgres::structure::SchemaHazard> },
    #[error("PostgreSQL could not roll back extension work in `{database}`: {rollback}")]
    ExtensionRollback { database: String, source: Box<Self>, rollback: Box<sqlx::Error> },
    #[error("could not reconcile the work schema in database `{database}`")]
    Work { database: String, source: zirbana_worker::error::Fault },
    #[error("PostgreSQL did not return the required {inventory} inventory")]
    RecoveryInventory { inventory: &'static str },
    #[error("could not decode the PostgreSQL {inventory} inventory")]
    RecoveryDecode { inventory: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("restored {schema}.{relation} {} and source {schema}.{relation} {}", actual, expected)]
    RecoveryRelation { schema: String, relation: String, expected: RelationRows, actual: RelationRows },
    #[error("restored large-object inventory {actual:?} differs from source {expected:?}")]
    RecoveryObjects { expected: [u64; 2], actual: [u64; 2] },
    #[error("restored extension {name} version {actual:?} differs from source {expected:?}")]
    RecoveryExtension { name: String, expected: Option<String>, actual: Option<String> },
    #[error("restored database setting {setting} value {actual:?} differs from source {expected:?}")]
    RecoverySetting { setting: String, expected: Option<serde_json::Value>, actual: Option<serde_json::Value> },
    #[error("{call} failed")]
    Postgres { call: Call, source: Box<sqlx::Error> },
    #[error("{call} failed")]
    Redis { call: Call, source: redis::RedisError },
    #[error("{call} failed")]
    S3 { call: Call, source: Box<aws_sdk_s3::Error> },
    #[error("could not construct {call}")]
    S3Input { call: Call, source: aws_sdk_s3::error::BuildError },
    #[error("{call} failed")]
    Iam { call: Call, source: Box<aws_sdk_iam::Error> },
    #[error("{call} answered no `{field}`")]
    Incomplete { call: Call, field: &'static str },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("SeaweedFS cannot store the expiry of {days} for bucket `{bucket}`")]
    Expiry { bucket: String, days: Days },
    #[error("bucket `{bucket}` has a separate anonymous-access policy")]
    PublicPolicy { bucket: String },
    #[error("could not walk the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    #[error("HTTP route for {host}{path} contains a query")]
    RouteQuery { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    RouteDuplicate { host: String, path: String, entry_point: String },
    #[error("response timeout {0:?} cannot be represented by Traefik")]
    RouteTimeout(Duration),
    #[error("Traefik upstream {0} does not name a socket")]
    RouteUpstream(String),
    #[error("Traefik upstream {0} has no retained backend identity")]
    RouteUnbound(SocketAddr),
    #[error("a Traefik routers file could not be written as TOML")]
    Toml(#[from] toml::ser::Error),
    #[error("a Traefik routers file could not be read as TOML")]
    RouteToml(#[from] toml::de::Error),
    #[error("a Traefik routers file contains invalid UTF-8")]
    RouteText(#[from] core::str::Utf8Error),
    #[error("could not encode a Traefik rule or transport")]
    RouteJson(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<ShareFailure> for NEVec<ShareFailure> {
    fn from(value: ShareFailure) -> Self { Self::new(value) }
}

impl From<&ShareFailure> for ExitCode {
    fn from(value: &ShareFailure) -> Self {
        match value {
            ShareFailure::Independent(failures) => failures.first().into(),
            ShareFailure::Options => Self::Config,
            ShareFailure::ExtensionRollback { source, .. } => source.as_ref().into(),
            ShareFailure::Unshared { member: _ } | ShareFailure::Toml(_) | ShareFailure::RouteJson(_) => Self::Software,
            ShareFailure::Work { database: _, source } if source.transient() => Self::Unavailable,
            ShareFailure::Refused(_)
            | ShareFailure::Occupied { .. }
            | ShareFailure::DatabaseConfiguration { .. }
            | ShareFailure::ClusterMismatch { .. }
            | ShareFailure::ConfigurationOverrides { .. }
            | ShareFailure::UnavailableSettings { .. }
            | ShareFailure::SchemaHazards { .. }
            | ShareFailure::Unported { instance: _, port: _ }
            | ShareFailure::Unkept { instance: _, word: _ }
            | ShareFailure::Keyless { instance: _, share: _, word: _ }
            | ShareFailure::Expiry { bucket: _, days: _ }
            | ShareFailure::PublicPolicy { bucket: _ }
            | ShareFailure::S3Input { .. }
            | ShareFailure::Work { database: _, source: _ }
            | ShareFailure::RouteQuery { .. }
            | ShareFailure::RouteDuplicate { .. }
            | ShareFailure::RouteTimeout(_)
            | ShareFailure::RouteUpstream(_)
            | ShareFailure::RouteUnbound(_)
            | ShareFailure::RecoveryRelation { .. }
            | ShareFailure::RecoveryObjects { .. }
            | ShareFailure::RecoveryExtension { .. }
            | ShareFailure::RecoverySetting { .. }
            | ShareFailure::Folder { folder: _, source: _ } => Self::DataErr,
            ShareFailure::Postgres { source, .. } => match source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() {
                Some("42501") => Self::NoPerm,
                Some(code) if code.starts_with("28") => Self::NoPerm,
                Some(code) if code.starts_with("22") || code.starts_with("23") || code.starts_with("42") => Self::DataErr,
                _ => Self::Unavailable,
            },
            ShareFailure::Redis { call: _, source: _ } | ShareFailure::S3 { call: _, source: _ } | ShareFailure::Iam { call: _, source: _ } => Self::Unavailable,
            ShareFailure::Undecoded { .. }
            | ShareFailure::Incomplete { .. }
            | ShareFailure::RouteToml(_)
            | ShareFailure::RouteText(_)
            | ShareFailure::RecoveryInventory { .. }
            | ShareFailure::RecoveryDecode { .. } => Self::Protocol,
            ShareFailure::Io(source) => source.kind().into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationRows {
    Missing,
    Unpopulated,
    Count(u64),
}

impl RelationRows {
    pub(super) const fn from_count(count: Option<&Option<u64>>) -> Self {
        match count {
            Some(Some(rows)) => Self::Count(*rows),
            Some(None) => Self::Unpopulated,
            None => Self::Missing,
        }
    }
}

impl fmt::Display for RelationRows {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(rows) => write!(out, "has {rows} rows"),
            Self::Unpopulated => out.write_str("is unpopulated"),
            Self::Missing => out.write_str("is missing"),
        }
    }
}
