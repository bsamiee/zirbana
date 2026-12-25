use core::fmt::Display;
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::Deserialize;
use sqlx::postgres::PgDatabaseError;
#[cfg(feature = "docker")]
use zirbana_docker::DockerError;

use crate::backup::InventoryDifference;
use crate::databases::DatabaseRefusal;
use crate::hazards::Hazard;
use crate::statements::DescribeError;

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
    #[error("could not change the schema of database {database} with `{statement}`")]
    SchemaApply { database: String, statement: String, source: Box<Self> },
    #[error("PostgreSQL's session of `{role}` on database `{database}` failed: {}", explained(error))]
    Session { role: String, database: String, error: Box<sqlx::Error> },
    #[error("{}", explained(_0))]
    Query(Box<sqlx::Error>),
    #[error("could not decode the answer of {tool}")]
    Decode { tool: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{}", _0.iter().format("\n"))]
    Restore(NEVec<InventoryDifference>),
    #[cfg(feature = "docker")]
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[cfg(feature = "docker")]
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
        let code = answered(failure).map(|answer| match answer.routine() {
            Some("simple_heap_update" | "simple_heap_delete") => b"40001".as_slice(),
            _ => answer.code().as_bytes(),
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

    pub(crate) fn all(failures: impl IntoIterator<Item = Self>) -> Result<(), Self> {
        NEVec::try_from_vec(failures.into_iter().collect()).map_or(Ok(()), |failures| Err(Self::independent(failures)))
    }

    pub(crate) fn unless(subject: impl Display, reasons: impl IntoIterator<Item = String>) -> Result<(), Self> {
        let reasons = reasons.into_iter().join(", ");
        reasons.is_empty().ok_or_else(|| Self::refused(subject, reasons))
    }

    pub(crate) fn within(self, role: &str, database: &str) -> Self {
        match self {
            Self::Independent(failures) => Self::Independent(failures.into_nonempty_iter().map(|failure| failure.within(role, database)).collect()),
            Self::Query(error) => Self::Session { role: role.to_owned(), database: database.to_owned(), error },
            #[cfg(feature = "docker")]
            Self::Cleanup { failure, cleanup } => Self::Cleanup { failure: Box::new(failure.within(role, database)), cleanup },
            _ => self,
        }
    }

    #[must_use]
    pub fn query(&self) -> Option<&sqlx::Error> {
        match self {
            Self::Independent(failures) => failures.first().query(),
            Self::Session { error, .. } | Self::Query(error) | Self::Statement(DescribeError::Unavailable { error, .. } | DescribeError::Catalog { error }) => Some(error),
            Self::SchemaApply { source, .. } => source.query(),
            #[cfg(feature = "docker")]
            Self::Cleanup { failure, .. } => failure.query(),
            _ => None,
        }
    }

    pub(crate) fn decode<'answer, T: Deserialize<'answer>>(tool: &'static str, answer: &'answer [u8]) -> Result<T, Self> {
        let mut json = serde_json::Deserializer::from_slice(answer);
        let value = serde_path_to_error::deserialize(&mut json)
            .and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)));
        value.map_err(|source| Self::Decode { tool, source })
    }

    pub(crate) fn answer(&self) -> Option<&PgDatabaseError> { answered(self.query()?) }

    #[must_use]
    pub fn code(&self) -> Option<&str> { self.answer().map(PgDatabaseError::code) }

    #[cfg(feature = "docker")]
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

fn answered(failure: &sqlx::Error) -> Option<&PgDatabaseError> { failure.as_database_error()?.try_downcast_ref() }

pub(crate) fn explained(failure: &sqlx::Error) -> String { answered(failure).map_or_else(|| failure.to_string(), stated) }

pub(crate) fn stated(answer: &PgDatabaseError) -> String {
    [Some(format!("{} (SQLSTATE {})", answer.message(), answer.code()).as_str()), answer.detail(), answer.hint()].into_iter().flatten().join("\n")
}
