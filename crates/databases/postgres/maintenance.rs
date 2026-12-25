use core::time::Duration;

use serde::Serialize;
use sqlx::{FromRow, PgConnection};

use crate::connection::{execute, execute_formatted, milliseconds};
use crate::errors::PostgresError;
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, FromRow)]
pub struct VacuumPriority {
    pub table: String,
    pub score: f64,
    pub for_wraparound: bool,
    pub needs_vacuum: bool,
    pub needs_analyze: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let statement = sqlx::query_scalar("SELECT concat('REPACK (CONCURRENTLY, ANALYZE) ', $1::text::regclass, ' USING INDEX ' || quote_ident($2::text))").bind(table).bind(index);
        let repacking = self.endpoints.with_session(database, async |connection| {
            execute(connection, format!("SET lock_timeout = {}", milliseconds(lock_timeout))).await?;
            Ok(execute_formatted(connection, statement).await?)
        });
        repacking.await
    }

    pub async fn vacuum_priorities(&self, database: &str) -> Result<Vec<VacuumPriority>, PostgresError> {
        let priorities = sqlx::query_as(
            "SELECT relid::regclass::text AS table, score, for_wraparound, do_vacuum AS needs_vacuum, do_analyze AS needs_analyze
             FROM pg_catalog.pg_stat_autovacuum_scores WHERE schemaname NOT IN ('pg_catalog', 'pg_toast', 'information_schema') ORDER BY score DESC, 1",
        );
        self.endpoints.with_session(database, async |connection| Ok(priorities.fetch_all(connection).await?)).await
    }
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection) -> Result<(), sqlx::Error> {
    for statement in sqlx::query_scalar::<_, String>(include_str!("maintenance/collations.sql")).fetch_all(&mut *connection).await? {
        execute(connection, statement).await?;
    }
    Ok(())
}
