use core::fmt::Display;
use std::{error::Report, io};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::Deserialize;
use sqlx::postgres::PgDatabaseError;
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

use crate::{backup::InventoryDifference, databases::DatabaseRefusal, hazards::Hazard, schema::changes::Changes, statements::DescribeError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PostgresError {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("PostgreSQL {subject} {reason}")]
    Refused { subject: String, reason: String },
    #[error("PostgreSQL runs cluster {found} in place of the recorded cluster {expected}")]
    ClusterMismatch { expected: u64, found: u64 },
    #[error(transparent)]
    Database(#[from] DatabaseRefusal),
    #[error(transparent)]
    Statement(#[from] DescribeError),
    #[error("schema `{schema}` already exists without the installation identity required by this declaration")]
    UnmanagedSchema { schema: String },
    #[error("schema `{schema}` differs from this installation. Reconcile it explicitly as the schema owner")]
    SchemaChanged { schema: String },
    #[error("database `{database}` requires approval of {}", hazards.iter().format(", "))]
    Hazards { database: String, hazards: NEVec<Hazard> },
    #[error("could not change the schema of database {database} with `{statement}`{}", match remaining.as_deref() {
        None => String::new(),
        Some(Ok(changes)) if changes.is_empty() => ". The catalog now matches the declaration".to_owned(),
        Some(Ok(changes)) => format!(". Remaining changes: {changes}"),
        Some(Err(failure)) => format!(". Remaining changes unknown: {}", Report::new(failure)),
    })]
    SchemaApply { database: String, statement: String, source: Box<Self>, remaining: Option<Box<Result<Changes, Self>>> },
    #[error("PostgreSQL's session of `{role}` on database `{database}` failed: {}", format_query_error(error))]
    Session { role: String, database: String, error: Box<sqlx::Error> },
    #[error("{}", format_query_error(_0))]
    Query(Box<sqlx::Error>),
    #[error("could not decode the output of {tool}")]
    Decode { tool: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{}", _0.iter().format("\n"))]
    Restore(NEVec<InventoryDifference>),
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[error("{}\ncleanup also failed: {}", Report::new(failure.as_ref()), Report::new(cleanup.as_ref()))]
    Cleanup { failure: Box<Self>, cleanup: Box<Self> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    Unreachable,
    Busy,
    Forbidden,
    Refused,
}

impl From<&sqlx::Error> for Cause {
    fn from(failure: &sqlx::Error) -> Self {
        let code = postgres_error(failure).map(|database_error| match database_error.routine() {
            Some("simple_heap_update" | "simple_heap_delete") => b"40001".as_slice(),
            _ => database_error.code().as_bytes(),
        });
        match (code, failure) {
            (Some(b"25P03" | b"25P04" | b"53000" | b"53200" | b"53300" | b"55006" | b"55P03" | b"57000" | b"57014" | b"57P05" | [b'4', b'0', ..]), _) | (None, sqlx::Error::PoolTimedOut) => Self::Busy,
            (Some(b"25006" | b"3D000" | b"53100" | b"57P01" | b"57P02" | b"57P03" | b"57P04" | b"XX001" | b"XX002" | [b'0' | b'5', b'8', ..]), _)
            | (None, sqlx::Error::Protocol(_) | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed) => Self::Unreachable,
            (None, sqlx::Error::Io(source)) if source.kind() != io::ErrorKind::InvalidData => Self::Unreachable,
            (Some(b"42501" | [b'2', b'8', ..]), _) => Self::Forbidden,
            _ => Self::Refused,
        }
    }
}

impl PostgresError {
    pub(crate) fn refused(subject: impl Display, reason: impl Display) -> Self { Self::Refused { subject: subject.to_string(), reason: reason.to_string() } }

    pub(crate) fn independent(failures: NEVec<Self>) -> Self {
        match failures.len().get() {
            1 => failures.into_nonempty_iter().next().0,
            _ => Self::Independent(failures),
        }
    }

    pub(crate) fn all(failures: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(failures.into_iter().collect()).map_or(Ok(()), |failures| Err(Self::independent(failures))) }

    pub(crate) fn unless(subject: impl Display, reasons: impl IntoIterator<Item = String>) -> Result<(), Self> {
        let reasons = reasons.into_iter().join(", ");
        reasons.is_empty().ok_or_else(|| Self::refused(subject, reasons))
    }

    pub(crate) fn with_session_context(self, role: &str, database: &str) -> Self {
        match self {
            Self::Independent(failures) => Self::Independent(failures.into_nonempty_iter().map(|failure| failure.with_session_context(role, database)).collect()),
            Self::Query(error) => Self::Session { role: role.to_owned(), database: database.to_owned(), error },
            Self::Cleanup { failure, cleanup } => Self::Cleanup { failure: Box::new(failure.with_session_context(role, database)), cleanup },
            _ => self,
        }
    }

    #[must_use]
    pub fn query(&self) -> Option<&sqlx::Error> {
        match self {
            Self::Independent(failures) => failures.first().query(),
            Self::Session { error, .. } | Self::Query(error) | Self::Statement(DescribeError::Unavailable { error, .. } | DescribeError::Catalog { error }) => Some(error),
            Self::SchemaApply { source, .. } => source.query(),
            Self::Cleanup { failure, .. } => failure.query(),
            _ => None,
        }
    }

    pub(crate) fn decode<'output, T: Deserialize<'output>>(tool: &'static str, mut json: serde_json::Deserializer<impl serde_json::de::Read<'output>>) -> Result<T, Self> {
        let value = serde_path_to_error::deserialize(&mut json)
            .and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)));
        value.map_err(|source| Self::Decode { tool, source })
    }

    pub(crate) fn database_error(&self) -> Option<&PgDatabaseError> { postgres_error(self.query()?) }

    #[must_use]
    pub fn code(&self) -> Option<&str> { self.database_error().map(PgDatabaseError::code) }

    pub(crate) fn cleaned<T>(outcome: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (outcome, cleanup) {
            (outcome, Ok(())) => outcome,
            (Ok(_), Err(cleanup)) => Err(cleanup),
            (Err(failure), Err(cleanup)) => Err(Self::Cleanup { failure: Box::new(failure), cleanup: Box::new(cleanup) }),
        }
    }
}

#[cfg(feature = "docker")]
impl From<DockerError> for PostgresError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

#[cfg(feature = "docker")]
impl From<NEVec<DockerError>> for PostgresError {
    fn from(failures: NEVec<DockerError>) -> Self { Self::independent(failures.into_nonempty_iter().map(Self::from).collect()) }
}

impl From<sqlx::Error> for PostgresError {
    fn from(source: sqlx::Error) -> Self { Self::Query(Box::new(source)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn postgres_error(failure: &sqlx::Error) -> Option<&PgDatabaseError> { failure.as_database_error()?.try_downcast_ref() }

pub(crate) fn format_query_error(failure: &sqlx::Error) -> String { postgres_error(failure).map_or_else(|| failure.to_string(), format_postgres_error) }

pub(crate) fn format_postgres_error(database_error: &PgDatabaseError) -> String {
    [Some(format!("{} (SQLSTATE {})", database_error.message(), database_error.code()).as_str()), database_error.detail(), database_error.hint()].into_iter().flatten().join("\n")
}
