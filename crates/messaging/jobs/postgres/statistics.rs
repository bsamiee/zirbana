use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};

use super::Postgres;
use super::schema::Schema;
use crate::errors::JobsError;
use crate::statistics::{ConsumerGroup, Outbox, Queue, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct QueueRow {
    name: String,
    ready: u64,
    delayed: u64,
    leased: u64,
    suspended: u64,
    paused: bool,
    dead: u64,
    oldest_ready: Option<Timestamp>,
}

#[derive(Deserialize)]
struct OutboxRow {
    queue: String,
    pending: u64,
    conflicts: u64,
    oldest_pending: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Postgres {
    pub async fn statistics(&self) -> Result<Option<Snapshot>, JobsError> { self.schema().statistics(&mut *self.pool().acquire().await?).await }
}

impl Schema {
    pub async fn statistics(&self, connection: &mut PgConnection) -> Result<Option<Snapshot>, JobsError> {
        let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
        let observed = sqlx::query_scalar::<_, Option<jiff_sqlx::Timestamp>>("SELECT CASE WHEN to_regclass($1) IS NOT NULL THEN transaction_timestamp() END").bind(self.qualify("jobs.queue"));
        let snapshot = match observed.fetch_one(&mut *transaction).await? {
            None => None,
            Some(at) => {
                let rows = sqlx::query_as::<_, (Json<Vec<QueueRow>>, Json<Vec<ConsumerGroup>>, Json<Vec<OutboxRow>>)>(self.sql(include_str!("statistics.sql")));
                let (Json(queues), Json(consumer_groups), Json(outboxes)) = rows.fetch_one(&mut *transaction).await?;
                let at = at.to_jiff();
                let age = |earlier: Timestamp| at.duration_since(earlier).max(SignedDuration::ZERO);
                let queues = queues
                    .into_iter()
                    .map(|QueueRow { name, ready, delayed, leased, suspended, paused, dead, oldest_ready }| Queue {
                        name,
                        ready,
                        delayed,
                        leased,
                        suspended,
                        paused,
                        dead,
                        oldest_ready: oldest_ready.map(age),
                    })
                    .collect();
                let outboxes =
                    outboxes.into_iter().map(|OutboxRow { queue, pending, conflicts, oldest_pending }| Outbox { queue, pending, conflicts, oldest_pending: oldest_pending.map(age) }).collect();
                Some(Snapshot { at, queues, consumer_groups, outboxes })
            }
        };
        transaction.commit().await?;
        Ok(snapshot)
    }
}
