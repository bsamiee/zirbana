use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use crate::connection::{execute, identifier, literal};
use crate::databases::{Claim, SchemaState};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub(crate) owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) schema: Option<SchemaState>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub(crate) settings_pending: bool,
}

impl Mark {
    pub(crate) fn new(owner: &str) -> Self { Self { owner: owner.to_owned(), schema: None, settings_pending: false } }

    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> (Claim, Option<Self>) {
        match comment.and_then(|comment| PostgresError::decode::<Self>("comment", comment.as_bytes()).ok()) {
            Some(mark) if mark.owner == owner => (Claim::Own, Some(mark)),
            Some(_) => (Claim::Another, None),
            None => (Claim::Nobody, None),
        }
    }

    pub(crate) async fn read(connection: &mut PgConnection, database: &str, owner: &str) -> Result<Option<Self>, sqlx::Error> {
        let comment = sqlx::query_scalar::<_, Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1");
        Ok(Self::decode(comment.bind(database).fetch_optional(connection).await?.flatten().as_deref(), owner).1)
    }

    pub(crate) async fn write(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> {
        let comment = serde_json::to_string(self).map_err(|source| sqlx::Error::Encode(source.into()))?;
        execute(connection, format!("COMMENT ON DATABASE {} IS {}", identifier(database), literal(&comment))).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn role_mark(owner: &str) -> String { serde_json::json!({ "owner": owner }).to_string() }

pub(crate) fn unowned(kind: &str, name: &str) -> PostgresError { PostgresError::refused(format_args!("{kind} `{name}`"), "exists without this owner's mark") }

pub(crate) async fn set_settings_pending(connection: &mut PgConnection, database: &str, owner: &str, pending: bool) -> Result<(), sqlx::Error> {
    let mark = Mark::read(connection, database, owner).await?;
    match mark {
        Some(mark) if mark.settings_pending == pending => Ok(()),
        mark => Mark { settings_pending: pending, ..mark.unwrap_or_else(|| Mark::new(owner)) }.write(connection, database).await,
    }
}
