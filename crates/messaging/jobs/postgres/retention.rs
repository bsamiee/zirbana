use futures::future::OptionFuture;
use futures::stream::{self, TryStreamExt};
use sqlx::{AssertSqlSafe, FromRow, PgExecutor};

use super::Postgres;
use super::schema::Schema;
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow)]
pub struct Expired {
    pub jobs: i32,
    pub signals: i32,
    pub messages: i32,
    pub records: i32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn delete_expired<'executor>(&self, executor: impl PgExecutor<'executor>) -> Result<Expired, JobsError> {
        Ok(sqlx::query_as(self.sql("SELECT deleted_jobs AS jobs, deleted_signals AS signals, deleted_messages AS messages, deleted_records AS records FROM jobs.delete_expired()"))
            .fetch_one(executor)
            .await?)
    }

    pub async fn advance_visibility_floor<'executor>(&self, executor: impl PgExecutor<'executor>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.advance_visibility_floor()")).fetch_one(executor).await?)
    }
}

impl Postgres {
    pub async fn drop_expired_partitions(&self) -> Result<i64, JobsError> {
        let (pool, schema) = (self.pool(), self.schema());
        let expired = sqlx::query_as::<_, (String, i64, Option<String>)>(schema.sql("SELECT stream, first_position, detach FROM jobs.expired_partitions()")).fetch_all(pool).await?;
        stream::iter(expired.into_iter().map(Ok))
            .try_fold(0, async |unread, (stream, position, detach)| {
                let detaching = detach.map(async |statement| sqlx::raw_sql(AssertSqlSafe(statement)).execute(pool).await);
                OptionFuture::from(detaching).await.transpose()?;
                let dropped = sqlx::query_scalar::<_, i64>(schema.sql("SELECT jobs.drop_partition($1, $2)")).bind(stream).bind(position).fetch_one(pool).await?;
                Ok(unread + dropped)
            })
            .await
    }
}
