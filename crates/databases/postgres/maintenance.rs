use core::time::Duration;

use serde::Serialize;
use sqlx::{FromRow, PgConnection};

use crate::connection::{execute, execute_formatted, milliseconds};
use crate::errors::PostgresError;
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
pub struct ExtensionIndex {
    pub name: String,
    pub extensions: Vec<String>,
    #[sqlx(try_from = "i64")]
    pub bytes: u64,
    pub is_outdated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, FromRow)]
pub struct VacuumPriority {
    pub table: String,
    pub score: f64,
    pub for_wraparound: bool,
    pub needs_vacuum: bool,
    pub needs_analyze: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn extension_indexes(&self, database: &str) -> Result<Vec<ExtensionIndex>, PostgresError> {
        self.endpoints.with_session(database, async |connection| Ok(extension_indexes(connection).await?)).await
    }

    pub async fn vacuum_priorities(&self, database: &str) -> Result<Vec<VacuumPriority>, PostgresError> {
        let priorities = sqlx::query_as(
            "SELECT relid::regclass::text AS table, score, for_wraparound, do_vacuum AS needs_vacuum, do_analyze AS needs_analyze
             FROM pg_catalog.pg_stat_autovacuum_scores ORDER BY do_vacuum OR do_analyze DESC, score DESC, 1",
        );
        self.endpoints.with_session(database, async |connection| Ok(priorities.fetch_all(connection).await?)).await
    }
}

pub(crate) async fn extension_indexes(connection: &mut PgConnection) -> Result<Vec<ExtensionIndex>, sqlx::Error> {
    sqlx::query_as(include_str!("maintenance/extension_indexes.sql")).fetch_all(connection).await
}

// --- [REBUILDS]

impl Server<'_> {
    pub async fn rebuild_indexes(&self, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
        self.endpoints.with_session(database, async |connection| rebuild(connection, database, indexes).await).await
    }

    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let statement = sqlx::query_scalar("SELECT concat('REPACK (CONCURRENTLY, ANALYZE) ', $1::text::regclass, ' USING INDEX ' || quote_ident($2::text))").bind(table).bind(index);
        let repacking = self.endpoints.with_session(database, async |connection| {
            execute(connection, format!("SET lock_timeout = {}", milliseconds(lock_timeout))).await?;
            Ok(execute_formatted(connection, statement).await?)
        });
        repacking.await
    }
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let outdated = sqlx::query_as::<_, (Vec<String>, String)>(include_str!("maintenance/collations.sql")).fetch_one(&mut *connection);
    let (indexes, refresh) = outdated.await?;
    rebuild(connection, database, &indexes).await?;
    Ok(execute(connection, refresh).await?)
}

async fn rebuild(connection: &mut PgConnection, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
    for statement in sqlx::query_scalar::<_, String>(include_str!("maintenance/rebuild.sql")).bind(indexes).fetch_all(&mut *connection).await? {
        change(connection, database, statement).await?;
    }
    Ok(())
}

pub(crate) async fn change(connection: &mut PgConnection, database: &str, statement: String) -> Result<(), PostgresError> {
    let changed = execute(connection, statement.clone()).await;
    changed.map_err(|source| PostgresError::SchemaApply { database: database.to_owned(), statement, source: Box::new(source.into()) })
}
