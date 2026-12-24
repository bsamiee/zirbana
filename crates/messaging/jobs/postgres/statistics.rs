use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::PgExecutor;
use sqlx::types::Json;

use super::schema::Schema;
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: Timestamp,
    pub queues: Vec<Queue>,
    pub consumer_groups: Vec<ConsumerGroup>,
    pub outboxes: Vec<Outbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub name: String,
    pub ready: u64,
    pub delayed: u64,
    pub leased: u64,
    pub suspended: u64,
    pub paused: bool,
    pub dead: u64,
    pub oldest_ready: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumerGroup {
    pub stream: String,
    pub name: String,
    pub position: i64,
    pub lag: u64,
    pub dropped: u64,
    pub leased: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbox {
    pub queue: String,
    pub pending: u64,
    pub conflicts: u64,
    pub oldest_pending: Option<SignedDuration>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Snapshot, JobsError> {
        #[derive(Deserialize)]
        struct Sample<Row> {
            #[serde(flatten)]
            row: Row,
            age_micros: Option<i128>,
        }

        let sample = sqlx::query_as::<_, (jiff_sqlx::Timestamp, Json<Vec<Sample<Queue>>>, Json<Vec<ConsumerGroup>>, Json<Vec<Sample<Outbox>>>)>(self.sql(include_str!("statistics.sql")));
        let (at, Json(queues), Json(consumer_groups), Json(outboxes)) = sample.fetch_one(executor).await?;
        let duration = |micros: Option<i128>| micros.map(SignedDuration::from_micros_i128);
        Ok(Snapshot {
            at: at.to_jiff(),
            queues: queues.into_iter().map(|Sample { row, age_micros }| Queue { oldest_ready: duration(age_micros), ..row }).collect(),
            consumer_groups,
            outboxes: outboxes.into_iter().map(|Sample { row, age_micros }| Outbox { oldest_pending: duration(age_micros), ..row }).collect(),
        })
    }
}
