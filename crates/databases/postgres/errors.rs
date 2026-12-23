use std::error::Report;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use crate::backup::InventoryDifference;
use crate::configuration::SettingsError;
use crate::schema::DefinitionError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "snake_case")]
pub enum OwnedObject {
    Role,
    Database,
}

#[derive(Debug, thiserror::Error)]
pub enum PostgresError {
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Independent(NEVec<Self>),
    #[error("`PGOPTIONS` is set, and its settings would reach every administration session")]
    SessionOptions,
    #[error("PostgreSQL {kind} `{name}` exists without this owner's mark")]
    Unowned { kind: OwnedObject, name: String },
    #[error("no password is available for PostgreSQL role `{role}`")]
    MissingPassword { role: String },
    #[error("PostgreSQL configuration for `{database}` failed: {reason}")]
    DatabaseConfiguration { database: String, reason: String },
    #[error("PostgreSQL's session of `{role}` on database `{database}` failed")]
    Session { role: String, database: String, source: Box<Self> },
    #[error(transparent)]
    Query(Box<sqlx::Error>),
    #[error("cannot change {object} of the declared schema without replacing it")]
    Drift { object: String },
    #[error("expected `create type`, `create domain` or `create table` in the declared schema, found `{statement}`")]
    Statement { statement: String },
    #[error(transparent)]
    Configuration(#[from] SettingsError),
    #[error(transparent)]
    Schema(#[from] DefinitionError),
    #[error("{}", _0.iter().format_with("\n", |difference, out| out(&Report::new(difference))))]
    Restore(NEVec<InventoryDifference>),
}

impl PostgresError {
    pub(crate) fn independent(failures: NEVec<Self>) -> Self {
        match failures.len().get() {
            1 => failures.into_nonempty_iter().next().0,
            _ => Self::Independent(failures),
        }
    }

    pub(crate) fn within(self, role: &str, database: &str) -> Self {
        match self {
            Self::Independent(failures) => Self::Independent(failures.into_nonempty_iter().map(|failure| failure.within(role, database)).collect()),
            Self::Query(_) | Self::Drift { .. } => Self::Session { role: role.to_owned(), database: database.to_owned(), source: Box::new(self) },
            _ => self,
        }
    }

    #[must_use]
    pub fn query(&self) -> Option<&sqlx::Error> {
        match self {
            Self::Independent(failures) => failures.first().query(),
            Self::Session { source, .. } => source.query(),
            Self::Query(source) => Some(source),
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
