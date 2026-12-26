use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{PgExecutor, types::Json};
use uuid::Uuid;

use super::schema::{Schema, StoredQueue};
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterFilter, GroupChange, JobStatus, Replay};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATISTICS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statistics {
    pub at: Timestamp,
    pub queues: Vec<QueueStatistics>,
    pub consumer_groups: Vec<GroupStatistics>,
    pub outboxes: Vec<OutboxStatistics>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueStatistics {
    pub name: String,
    pub ready: u64,
    pub delayed: u64,
    pub leased: u64,
    pub suspended: u64,
    pub paused: bool,
    pub retired: bool,
    pub dead: u64,
    pub oldest_ready: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupStatistics {
    pub stream: String,
    pub name: String,
    pub position: i64,
    pub lag: u64,
    pub dropped: u64,
    pub leased: u64,
    pub paused: bool,
    pub dead: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxStatistics {
    pub queue: String,
    pub pending: u64,
    pub conflicts: u64,
    pub oldest_pending: Option<SignedDuration>,
}

// --- [CONFLICTS]

#[derive(Debug, Deserialize)]
pub struct ConflictingMessage {
    pub id: Uuid,
    pub queue: String,
    pub signal: Option<String>,
    pub key: Option<String>,
    pub sent_at: Timestamp,
    pub conflicted_at: Timestamp,
    pub refusal: Option<String>,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! scalar_queries {
    ($($name:ident($($argument:ident: $type:ty),+) -> $answer:ty = $call:literal;)+) => {
        impl Schema {$(
            pub async fn $name(&self, executor: impl PgExecutor<'_>, $($argument: $type),+) -> Result<$answer, JobsError> {
                Ok(sqlx::query_scalar(self.sql($call))$(.bind($argument))+.fetch_one(executor).await?)
            }
        )+}
    };
}

scalar_queries! {
    cancel(queue: &str, id: Uuid) -> bool = "SELECT jobs.cancel($1, $2)";
    replay(id: Uuid) -> Replay = "SELECT jobs.replay($1)";
    discard_dead(queue: &str, id: Uuid) -> bool = "SELECT jobs.discard_dead($1, $2)";
    pause(queue: &str, paused: bool) -> bool = "SELECT jobs.pause($1, $2)";
    retire(queue: &str) -> bool = "SELECT jobs.retire($1)";
    route_to_version(queue: &str, version: &str) -> () = "SELECT jobs.route_to_version($1, $2)";
    delete_group(stream: &str, group: &str) -> GroupChange = "SELECT jobs.move_group($1, $2, NULL)";
    forget_destination(queue: &str) -> () = "SELECT jobs.forget_destination($1)";
    resolve_conflict(queue: &str, id: Uuid, resolution: ConflictResolution) -> bool = "SELECT jobs.resolve_conflict($1, $2, $3::jobs.conflict_resolution)";
}

impl Schema {
    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        let Json(queues) = sqlx::query_scalar(self.sql("SELECT jobs.queues()")).fetch_one(executor).await?;
        Ok(queues)
    }

    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Statistics, JobsError> {
        let Json(statistics) = sqlx::query_scalar(self.sql("SELECT jobs.statistics()")).fetch_one(executor).await?;
        Ok(statistics)
    }

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<Option<JobStatus>, JobsError> {
        let status = sqlx::query_scalar::<_, Option<Json<JobStatus>>>(self.sql("SELECT jobs.status($1, $2)")).bind(queue).bind(id);
        Ok(status.fetch_one(executor).await?.map(|Json(status)| status))
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, queue: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id)).unzip();
        let letters = sqlx::query_scalar(self.sql("SELECT jobs.dead_letters($1, $2, $3, $4, $5)")).bind(queue).bind(NonZero::<i32>::from(limit));
        let letters = letters.bind(cause.map(|cause| cause.to_string())).bind(after_at).bind(after_id).fetch_all(executor).await?;
        Ok(letters.into_iter().map(|Json(letter)| letter).collect())
    }

    pub async fn conflicts(&self, executor: impl PgExecutor<'_>, queue: &str, limit: NonZero<u16>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let conflicts = sqlx::query_scalar(self.sql("SELECT jobs.conflicts($1, $2)")).bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(executor).await?;
        Ok(conflicts.into_iter().map(|Json(conflict)| conflict).collect())
    }
}
