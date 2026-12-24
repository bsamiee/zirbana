use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use crate::connection::execute_formatted;
use crate::databases::SchemaState;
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

    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> Option<Self> { PostgresError::decode::<Self>("comment", comment?.as_bytes()).ok().filter(|mark| mark.owner == owner) }

    pub(crate) fn is_other(comment: Option<&str>) -> bool { comment.is_some_and(|comment| PostgresError::decode::<Self>("comment", comment.as_bytes()).is_ok()) }

    pub(crate) async fn read(connection: &mut PgConnection, database: &str, owner: &str) -> Result<Option<Self>, sqlx::Error> {
        let comment = sqlx::query_scalar::<_, Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1")
            .bind(database)
            .fetch_optional(connection)
            .await?
            .flatten();
        Ok(Self::decode(comment.as_deref(), owner))
    }

    pub(crate) async fn write(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> {
        let comment = serde_json::to_string(self).map_err(|source| sqlx::Error::Encode(source.into()))?;
        execute_formatted(connection, sqlx::query_scalar("SELECT pg_catalog.format('COMMENT ON DATABASE %I IS %L', $1::text, $2::text)").bind(database).bind(comment)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn role_mark(owner: &str) -> String { serde_json::json!({ "owner": owner }).to_string() }

pub(crate) async fn set_settings_pending(connection: &mut PgConnection, database: &str, owner: &str, pending: bool) -> Result<(), sqlx::Error> {
    let mark = Mark::read(connection, database, owner).await?;
    match mark {
        Some(mark) if mark.settings_pending == pending => Ok(()),
        mark => Mark { settings_pending: pending, ..mark.unwrap_or_else(|| Mark::new(owner)) }.write(connection, database).await,
    }
}
