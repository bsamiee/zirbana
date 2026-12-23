use std::error::Report;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use crate::backup::RestoreError;
use crate::configuration::SettingsError;
use crate::schema::DefinitionError;
use crate::schema::comparison::DriftError;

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
    Session { role: String, database: String, source: Box<sqlx::Error> },
    #[error("PostgreSQL's session on database `{database}` also failed to roll back: {rollback}")]
    Rollback { database: String, source: Box<Self>, rollback: Box<sqlx::Error> },
    #[error(transparent)]
    Configuration(#[from] SettingsError),
    #[error(transparent)]
    Schema(#[from] DefinitionError),
    #[error("could not reconcile a schema of database `{database}`")]
    Drift { database: String, source: DriftError },
    #[error(transparent)]
    Restore(#[from] RestoreError),
}

impl PostgresError {
    pub(crate) fn independent(failures: NEVec<Self>) -> Self {
        match failures.len().get() {
            1 => failures.into_nonempty_iter().next().0,
            _ => Self::Independent(failures),
        }
    }

    pub(crate) fn is_lock_timeout(&self) -> bool { matches!(self, Self::Drift { source: DriftError::Query(sqlx::Error::Database(source)), .. } if source.code().as_deref() == Some("55P03")) }
}

impl From<PostgresError> for NEVec<PostgresError> {
    fn from(value: PostgresError) -> Self { Self::new(value) }
}
