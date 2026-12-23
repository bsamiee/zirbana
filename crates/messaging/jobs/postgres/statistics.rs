use sqlx::types::Json;

use super::Postgres;
use crate::errors::JobsError;
use crate::statistics::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Postgres {
    pub async fn statistics(&self) -> Result<Option<Snapshot>, JobsError> {
        let begin = "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL intervalstyle = iso_8601";
        let mut transaction = self.pool().begin_with(begin).await?;
        if !sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL").bind(self.schema().qualify("jobs.queue")).fetch_one(&mut *transaction).await? {
            return Ok(None);
        }
        let Json(snapshot) = sqlx::query_scalar(self.schema().sql(include_str!("statistics.sql"))).fetch_one(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(Some(snapshot))
    }
}
