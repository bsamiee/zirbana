use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{
    PgConnection, PgExecutor, Transaction,
    postgres::PgBindIterExt,
    types::{Json, Text},
};
use uuid::Uuid;

use super::schema::{Schema, StoredQueue};
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, JobStatus, Replay};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATISTICS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Statistics {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    pub runs_schedules: bool,
    pub queues: Vec<QueueStatistics>,
    pub streams: Vec<StreamStatistics>,
    pub consumer_groups: Vec<GroupStatistics>,
    pub outboxes: Vec<OutboxStatistics>,
    pub draining_workers: Vec<DrainingWorker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QueueStatistics {
    pub name: String,
    pub ready: u64,
    pub delayed: u64,
    pub leased: u64,
    pub suspended: u64,
    pub paused: bool,
    pub retired: bool,
    pub dead: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest_ready: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamStatistics {
    pub name: String,
    pub paused: bool,
    pub retired: bool,
    pub next_position: i64,
    pub partition_size: u64,
    pub pending: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GroupStatistics {
    pub stream: String,
    pub name: String,
    pub position: i64,
    pub oldest_unfinished: Option<i64>,
    pub blocked: bool,
    pub lag: u64,
    pub dropped: u64,
    pub leased: u64,
    pub paused: bool,
    pub dead: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutboxStatistics {
    pub queue: String,
    pub pending: u64,
    pub conflicts: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest_pending: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DrainingWorker {
    pub id: Uuid,
    pub process: u32,
    pub queue: String,
    pub group: Option<String>,
    pub version: Option<String>,
    pub handling: Vec<Uuid>,
    pub settling: Vec<Uuid>,
    pub leasing: bool,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub handling_remaining: SignedDuration,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub shutdown_remaining: SignedDuration,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeadLetterEvent {
    pub queue: String,
    pub address: Option<String>,
    pub id: Uuid,
    pub finished: Timestamp,
    pub released_at: Option<Timestamp>,
    pub key: Option<String>,
    pub group: Option<String>,
    pub cause: DeadLetterCause,
    pub failure: Option<String>,
}

// --- [CONFLICTS]

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConflictingMessage {
    pub id: Uuid,
    pub queue: String,
    pub signal: Option<String>,
    pub key: Option<String>,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub sent_at: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub conflicted_at: Timestamp,
    pub refusal: Option<String>,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::FromStr, sqlx::Type)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! scalar_queries {
    ($($name:ident($($argument:ident: $type:ty $(=> $encode:path)?),+) -> $answer:ty = $call:literal;)+) => {
        impl Schema {$(
            pub async fn $name(&self, executor: impl PgExecutor<'_>, $($argument: $type),+) -> Result<$answer, JobsError> {
                Ok(sqlx::query_scalar(self.sql($call))$(.bind(scalar_queries!(@bind $argument $(=> $encode)?)))+.fetch_one(executor).await?)
            }
        )+}
    };
    (@bind $value:ident) => { $value };
    (@bind $value:ident => $encode:path) => { $encode($value) };
}

fn occurrence(at: Timestamp) -> Option<jiff_sqlx::Timestamp> { at.subsec_nanosecond().unsigned_abs().is_multiple_of(1_000).then(|| at.into()) }

scalar_queries! {
    cancel(queue: &str, id: Uuid) -> bool = "SELECT jobs.cancel($1, $2)";
    replay(queue: &str, id: Uuid, finished: Timestamp => occurrence) -> Replay = "SELECT jobs.replay($1, $2, $3)";
    release_dead(queue: &str, id: Uuid, finished: Timestamp => occurrence) -> bool = "SELECT jobs.release_dead($1, $2, $3)";
    discard_dead(queue: &str, id: Uuid, finished: Timestamp => occurrence) -> bool = "SELECT jobs.discard_dead($1, $2, $3)";
    pause(queue: &str, paused: bool) -> bool = "SELECT jobs.pause($1, $2)";
    retire(queue: &str) -> bool = "SELECT jobs.retire($1)";
    run_schedules(run: bool) -> bool = "SELECT jobs.run_schedules($1)";
    route_to_version(queue: &str, version: &str, group: Option<&str>) -> i64 = "SELECT jobs.route_to_version($1, $2, $3)";
    delete_group(stream: &str, group: &str) -> GroupChange = "SELECT jobs.move_group($1, $2, NULL)";
    forget_destination(queue: &str) -> () = "SELECT jobs.forget_destination($1)";
    resolve_conflict(queue: &str, id: Uuid, resolution: ConflictResolution) -> bool = "SELECT jobs.resolve_conflict($1, $2, $3::jobs.conflict_resolution)";
}

impl Schema {
    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        let Json(queues) = sqlx::query_scalar(self.sql("SELECT jobs.queues()")).fetch_one(executor).await?;
        Ok(queues)
    }

    pub async fn queue(&self, executor: impl PgExecutor<'_>, name: &str) -> Result<Option<StoredQueue>, JobsError> {
        let found: Option<Json<StoredQueue>> = sqlx::query_scalar(self.sql("SELECT jobs.queues($1) -> $1::text")).bind(name).fetch_one(executor).await?;
        Ok(found.map(|Json(queue)| queue))
    }

    pub async fn lock_queue_at(&self, transaction: &mut Transaction<'_, sqlx::Postgres>, address: &str) -> Result<Option<StoredQueue>, JobsError> {
        let find = "SELECT (SELECT q.name FROM jobs.queue q WHERE q.address = $1 AND (NOT q.retired OR jobs.holds_records(q)) FOR NO KEY UPDATE)";
        let native: Option<String> = sqlx::query_scalar(self.sql(find)).bind(address).fetch_one(&mut **transaction).await?;
        match native {
            Some(name) => self.queue(&mut **transaction, &name).await,
            None => Ok(None),
        }
    }

    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Statistics, JobsError> {
        let Json(statistics) = sqlx::query_scalar(self.sql("SELECT jobs.statistics()")).fetch_one(executor).await?;
        Ok(statistics)
    }

    pub async fn statistics_for(&self, executor: impl PgExecutor<'_>, queue: &str) -> Result<Statistics, JobsError> {
        let Json(statistics) = sqlx::query_scalar(self.sql("SELECT jobs.statistics(q.name) FROM jobs.find_queue($1) q")).bind(queue).fetch_one(executor).await?;
        Ok(statistics)
    }

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<Option<JobStatus>, JobsError> {
        let status = sqlx::query_scalar::<_, Option<Json<JobStatus>>>(self.sql("SELECT jobs.status($1, $2)")).bind(queue).bind(id);
        Ok(status.fetch_one(executor).await?.map(|Json(status)| status))
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, queue: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after, key, group } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id)).unzip();
        let letters = sqlx::query_scalar(self.sql("SELECT * FROM jobs.dead_letters($1, $2, $3, $4, $5, $6, $7)")).bind(queue).bind(NonZero::<i32>::from(limit));
        let letters = letters.bind(cause.map(Text)).bind(after_at).bind(after_id).bind(key).bind(group).fetch_all(executor).await?;
        Ok(letters.into_iter().map(|Json(letter)| letter).collect())
    }

    pub async fn release_dead_letters<E>(
        &self,
        connection: &mut PgConnection,
        page: NonZero<u16>,
        accept: impl AsyncFn(&[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, E>,
    ) -> Result<Result<(), E>, JobsError> {
        let mut events = self.dead_letter_events(&mut *connection, page, None).await?;
        while let Some(last) = events.last() {
            match accept(&events).await {
                Ok(accepted) => self.release_dead_batch(&mut *connection, events.iter().filter(|event| accepted.contains(&event.id))).await?,
                Err(refusal) => return Ok(Err(refusal)),
            };
            events = self.dead_letter_events(&mut *connection, page, Some(last)).await?;
        }
        Ok(Ok(()))
    }

    async fn dead_letter_events(&self, executor: impl PgExecutor<'_>, limit: NonZero<u16>, after: Option<&DeadLetterEvent>) -> Result<Vec<DeadLetterEvent>, JobsError> {
        let letters = sqlx::query_scalar(self.sql("SELECT * FROM jobs.dead_letter_events($1, $2, $3, $4)"))
            .bind(NonZero::<i32>::from(limit))
            .bind(after.map(|event| event.queue.as_str()))
            .bind(after.and_then(|event| occurrence(event.finished)))
            .bind(after.map(|event| event.id));
        Ok(letters.fetch_all(executor).await?.into_iter().map(|Json(letter)| letter).collect())
    }

    async fn release_dead_batch<'row>(&self, executor: impl PgExecutor<'_>, events: impl Iterator<Item = &'row DeadLetterEvent> + Clone + 'row) -> Result<i64, JobsError> {
        let query = self.sql("SELECT jobs.release_dead_batch($1, $2, $3)");
        let release = sqlx::query_scalar(query)
            .bind(events.clone().map(|event| event.queue.as_str()).bind_iter())
            .bind(events.clone().map(|event| event.id).bind_iter())
            .bind(events.map(|event| occurrence(event.finished)).bind_iter());
        Ok(release.fetch_one(executor).await?)
    }

    pub async fn conflicts(&self, executor: impl PgExecutor<'_>, queue: &str, limit: NonZero<u16>, after: Option<(Timestamp, Uuid)>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let (at, id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id)).unzip();
        let conflicts = sqlx::query_scalar(self.sql("SELECT jobs.conflicts($1, $2, $3, $4)")).bind(queue).bind(NonZero::<i32>::from(limit)).bind(at).bind(id).fetch_all(executor).await?;
        Ok(conflicts.into_iter().map(|Json(conflict)| conflict).collect())
    }
}
