use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};

use super::Postgres;
use crate::errors::Fault;
use crate::observation::{Outbox, Queue, Reader, Snapshot};

#[derive(Deserialize)]
struct Queued {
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
struct Outboxed {
    queue: String,
    pending: u64,
    parked: u64,
    oldest_pending: Option<Timestamp>,
}

impl Postgres {
    pub async fn observe(&self) -> Result<Option<Snapshot>, Fault> { observe(&mut *self.pool().acquire().await?).await }
}

pub async fn observe(connection: &mut PgConnection) -> Result<Option<Snapshot>, Fault> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
    let seen = sqlx::query_scalar::<_, Option<jiff_sqlx::Timestamp>>("SELECT CASE WHEN to_regclass('zirbana.queue') IS NOT NULL THEN transaction_timestamp() END").fetch_one(&mut *transaction).await?;
    let snapshot = match seen {
        None => None,
        Some(at) => {
            let (Json(queues), Json(readers), Json(outboxes)) =
                sqlx::query_as::<_, (Json<Vec<Queued>>, Json<Vec<Reader>>, Json<Vec<Outboxed>>)>(include_str!("observation.sql")).fetch_one(&mut *transaction).await?;
            let at = at.to_jiff();
            let age = |earlier: Timestamp| at.duration_since(earlier).max(SignedDuration::ZERO);
            let queues = queues
                .into_iter()
                .map(|Queued { name, ready, delayed, leased, suspended, paused, dead, oldest_ready }| Queue {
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
            let outboxes = outboxes.into_iter().map(|Outboxed { queue, pending, parked, oldest_pending }| Outbox { queue, pending, parked, oldest_pending: oldest_pending.map(age) }).collect();
            Some(Snapshot { at, queues, readers, outboxes })
        }
    };
    transaction.commit().await?;
    Ok(snapshot)
}
