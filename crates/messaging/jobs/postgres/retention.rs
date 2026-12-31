use core::time::Duration;
use std::error::Report;

use serde::de::IgnoredAny;
use sqlx::{ConnectOptions, PgConnection, PgExecutor, PgPool};
use tokio::time::sleep;
use zirbana_postgres::{installation::QualifiedName, partitions::retire};

use super::schema::Schema;
use super::{REQUEST_LIMIT, RESPONSE_LIMIT, ask, with_connection};
use crate::errors::JobsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> { Ok(Duration::from_micros(ask!(self, executor, "jobs.microseconds(jobs.maintain())"))) }

    pub async fn retire_partitions(&self, connection: &mut PgConnection) -> Result<(), JobsError> {
        let named = |name: String| QualifiedName { schema: self.to_string(), name };
        let records = named("stream_record".to_owned());
        for partition in self.retired_partitions(&mut *connection).await? {
            retire(connection, &records, &named(partition)).await.map_err(self.failed())?;
        }
        let IgnoredAny = ask!(self, connection, "jobs.forget_partitions()");
        Ok(())
    }

    async fn retired_partitions(&self, executor: impl PgExecutor<'_>) -> Result<Vec<String>, JobsError> {
        Ok(ask!(
            self,
            executor,
            "array(SELECT c.relname FROM jobs.stream_partition p JOIN pg_catalog.pg_class c ON c.oid = p.relation LEFT JOIN pg_catalog.pg_inherits i ON i.inhrelid = c.oid
                   WHERE p.retired AND pg_has_role(c.relowner, 'USAGE') ORDER BY i.inhdetachpending DESC NULLS LAST, c.oid)"
        ))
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
