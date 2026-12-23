use sqlx::types::Json;
use sqlx::{Connection, PgConnection};

use super::Postgres;
use super::schema::Schema;
use crate::errors::JobsError;
use crate::statistics::Snapshot;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Postgres {
    pub async fn statistics(&self) -> Result<Option<Snapshot>, JobsError> { self.schema().statistics(&mut *self.pool().acquire().await?).await }
}

impl Schema {
    pub async fn statistics(&self, connection: &mut PgConnection) -> Result<Option<Snapshot>, JobsError> {
        let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp; SET LOCAL intervalstyle = iso_8601").await?;
        let installed = sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL").bind(self.qualify("jobs.queue")).fetch_one(&mut *transaction).await?;
        let snapshot = if installed { Some(sqlx::query_scalar::<_, Json<Snapshot>>(self.sql(include_str!("statistics.sql"))).fetch_one(&mut *transaction).await?.0) } else { None };
        transaction.commit().await?;
        Ok(snapshot)
    }
}
