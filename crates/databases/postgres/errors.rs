use core::fmt::Display;
use core::time::Duration;
use std::error::Report;
use std::io;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use crate::backup::InventoryDifference;
use crate::schema::hazards::Hazard;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PostgresError {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("`PGOPTIONS` is set, and its settings would reach every administration session")]
    SessionOptions,
    #[error("PostgreSQL {subject} {reason}")]
    Refused { subject: String, reason: String },
    #[error("schema `{schema}` already exists without the installation identity required by this declaration")]
    UnmanagedSchema { schema: String },
    #[error("schema `{schema}` differs from this installation. Reconcile it explicitly as the schema owner")]
    SchemaChanged { schema: String },
    #[error("database `{database}` requires approval of {}", hazards.iter().format(", "))]
    Hazards { database: String, hazards: NEVec<Hazard> },
    #[error("PostgreSQL's session of `{role}` on database `{database}` failed")]
    Session { role: String, database: String, source: Box<sqlx::Error> },
    #[error(transparent)]
    Query(Box<sqlx::Error>),
    #[error("PostgreSQL did not load its configuration file within {0:?}")]
    NotLoaded(Duration),
    #[error("could not decode the answer of {tool}")]
    Decode { tool: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{}", _0.iter().format("\n"))]
    Restore(NEVec<InventoryDifference>),
}

impl PostgresError {
    pub(crate) fn refused(subject: impl Display, reason: impl Display) -> Self { Self::Refused { subject: subject.to_string(), reason: reason.to_string() } }

    pub(crate) fn independent(failures: NEVec<Self>) -> Self {
        match failures.len().get() {
            1 => failures.into_nonempty_iter().next().0,
            _ => Self::Independent(failures),
        }
    }

    pub(crate) fn within(self, role: &str, database: &str) -> Self {
        match self {
            Self::Independent(failures) => Self::Independent(failures.into_nonempty_iter().map(|failure| failure.within(role, database)).collect()),
            Self::Query(source) => Self::Session { role: role.to_owned(), database: database.to_owned(), source },
            _ => self,
        }
    }

    #[must_use]
    pub fn query(&self) -> Option<&sqlx::Error> {
        match self {
            Self::Independent(failures) => failures.first().query(),
            Self::Session { source, .. } | Self::Query(source) => Some(source),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for PostgresError {
    fn from(source: sqlx::Error) -> Self { Self::Query(Box::new(source)) }
}

impl From<PostgresError> for NEVec<PostgresError> {
    fn from(failure: PostgresError) -> Self { Self::new(failure) }
}
