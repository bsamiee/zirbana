use core::num::NonZero;
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;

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
pub enum SharesError {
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
    #[error("PostgreSQL server `{server}` configuration failed: {reason}")]
    ServerConfiguration { server: String, reason: String },
    #[error("database {database} requires structure.allow for {}", hazards.iter().format(", "))]
    SchemaHazards { database: String, hazards: NEVec<crate::postgres::structure::SchemaHazard> },
    #[error("PostgreSQL could not roll back extension work in `{database}`: {rollback}")]
    ExtensionRollback { database: String, source: Box<Self>, rollback: Box<sqlx::Error> },
    #[error("could not reconcile the work schema in database `{database}`")]
    Work { database: String, source: zirbana_worker::error::WorkerError },
    #[error("{call} failed")]
    Postgres { call: Call, source: Box<sqlx::Error> },
    #[error("{call} failed")]
    Redis { call: Call, source: redis::RedisError },
    #[error("the default Redis user is reserved for administration")]
    RedisAdmin,
    #[error("{call} failed")]
    S3 { call: Call, source: Box<aws_sdk_s3::Error> },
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
    #[error("`{}` holds no UTF-8 text", file.display())]
    Text { file: PathBuf, source: FromUtf8Error },
    #[error("could not walk the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    #[error("a Traefik routers file could not be written as TOML")]
    Toml(#[from] toml::ser::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<SharesError> for NEVec<SharesError> {
    fn from(value: SharesError) -> Self { Self::new(value) }
}

impl From<&SharesError> for ExitCode {
    fn from(value: &SharesError) -> Self {
        match value {
            SharesError::Options => Self::Config,
            SharesError::ExtensionRollback { source, .. } => source.as_ref().into(),
            SharesError::Unshared { member: _ } | SharesError::Toml(_) => Self::Software,
            SharesError::Work { database: _, source } if source.transient() => Self::Unavailable,
            SharesError::Refused(_)
            | SharesError::RedisAdmin
            | SharesError::Occupied { .. }
            | SharesError::DatabaseConfiguration { .. }
            | SharesError::ServerConfiguration { .. }
            | SharesError::SchemaHazards { .. }
            | SharesError::Unported { instance: _, port: _ }
            | SharesError::Unkept { instance: _, word: _ }
            | SharesError::Keyless { instance: _, share: _, word: _ }
            | SharesError::Expiry { bucket: _, days: _ }
            | SharesError::PublicPolicy { bucket: _ }
            | SharesError::Work { database: _, source: _ }
            | SharesError::Text { file: _, source: _ }
            | SharesError::Folder { folder: _, source: _ } => Self::DataErr,
            SharesError::Postgres { call: _, source: _ } | SharesError::Redis { call: _, source: _ } | SharesError::S3 { call: _, source: _ } | SharesError::Iam { call: _, source: _ } =>
                Self::Unavailable,
            SharesError::Undecoded { call: _, source: _ } | SharesError::Incomplete { call: _, field: _ } => Self::Protocol,
            SharesError::Io(source) => source.kind().into(),
        }
    }
}
