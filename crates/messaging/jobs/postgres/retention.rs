use core::time::Duration;
use std::error::Report;

use sqlx::{ConnectOptions, PgConnection, PgExecutor, PgPool};
use tokio::time::sleep;
use zirbana_postgres::{installation::QualifiedName, partitions::retire};

use super::schema::Schema;
use super::{REQUEST_LIMIT, RESPONSE_LIMIT, with_connection};
use crate::errors::JobsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> {
        let wait = sqlx::query_scalar::<_, jiff_sqlx::Span>(self.sql("SELECT jobs.maintain()")).fetch_one(executor).await?;
        Ok(Duration::try_from(wait.to_jiff()).unwrap_or(REQUEST_LIMIT))
    }

    pub async fn retire_partitions(&self, connection: &mut PgConnection) -> Result<(), JobsError> {
        let named = |name: String| QualifiedName { schema: self.to_string(), name };
        let records = named("stream_record".to_owned());
        for partition in self.retired_partitions(&mut *connection).await? {
            retire(connection, &records, &named(partition)).await.map_err(self.failed())?;
        }
        Ok(sqlx::query(self.sql("SELECT jobs.forget_partitions()")).execute(connection).await.map(drop)?)
    }

    async fn retired_partitions(&self, executor: impl PgExecutor<'_>) -> Result<Vec<String>, JobsError> {
        let retired = "SELECT c.relname::text FROM jobs.stream_partition p JOIN pg_catalog.pg_class c ON c.oid = p.relation LEFT JOIN pg_catalog.pg_inherits i ON i.inhrelid = c.oid
                       WHERE p.retired AND pg_has_role(c.relowner, 'USAGE') ORDER BY i.inhdetachpending DESC NULLS LAST, c.oid";
        Ok(sqlx::query_scalar(self.sql(retired)).fetch_all(executor).await?)
    }

    pub(super) async fn keep_maintained(&self, pool: &PgPool) -> ! {
        loop {
            let maintaining = with_connection(pool, REQUEST_LIMIT, async |connection| Ok::<_, JobsError>((self.maintain(&mut *connection).await?, self.retired_partitions(connection).await?)));
            let next = match maintaining.await {
                Ok((next, retired)) if retired.is_empty() => next,
                Ok((next, _)) => self.drop_partitions(pool).await.map_or(REQUEST_LIMIT, |()| next),
                Err(_) => REQUEST_LIMIT,
            };
            sleep(next).await;
        }
    }

    async fn drop_partitions(&self, pool: &PgPool) -> Result<(), JobsError> {
        let mut session = pool.connect_options().connect().await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, false)").bind(format!("{}ms", RESPONSE_LIMIT.as_millis())).execute(&mut session).await?;
        let retired = self.retire_partitions(&mut session).await;
        retired.inspect_err(|error| tracing::warn!(error = %Report::new(error), "Expired partitions of a stream wait for the next round"))
    }
}
