use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio::time::sleep;
use uuid::Uuid;

use super::schema::{Schema, StoredQueue};
use super::{REQUEST_LIMIT, ask};
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, Lease, NewJob, Replay};
use crate::schedule::PositiveDuration;
use crate::worker::state_machine::Recorded;
use crate::workflow::{Operation, OperationKind, StepRequest};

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

macro_rules! calls {
    ($($name:ident($($argument:ident: $type:ty),+) -> $answer:ty = $call:literal;)+) => {
        impl Schema {$(
            pub async fn $name(&self, executor: impl PgExecutor<'_>, $($argument: $type),+) -> Result<$answer, JobsError> {
                Ok(sqlx::query_scalar(self.sql($call))$(.bind($argument))+.fetch_one(executor).await?)
            }
        )+}
    };
}

calls! {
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
    pub async fn send(&self, executor: impl PgExecutor<'_>, queue: &str, job: &NewJob) -> Result<Uuid, JobsError> {
        let NewJob { payload, key, delay, headers } = job;
        let send = sqlx::query_scalar(self.sql("SELECT jobs.send($1, $2::json, $3, $4, $5)")).bind(queue).bind(payload.get());
        Ok(send.bind(key.as_deref()).bind(delay.map(PositiveDuration::get)).bind(Json(headers)).fetch_one(executor).await?)
    }

    pub async fn send_batch<'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<Uuid>, JobsError> {
        let send = sqlx::query_scalar(self.sql("SELECT * FROM jobs.send_batch($1, $2, $3, $4, $5)"))
            .bind(jobs.clone().map(|(name, _)| name).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.key.as_deref()).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
            .bind(jobs.map(|(_, job)| Json(&job.headers)).bind_iter());
        Ok(send.fetch_all(executor).await?)
    }

    pub async fn signal(&self, executor: impl PgExecutor<'_>, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = sqlx::query_scalar::<_, i32>(self.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).unwrap_or_default())
    }

    // --- [DELIVERIES]

    pub async fn complete(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?)
    }

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, step: (&str, NonZero<u32>), is_concurrent: bool, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let (name, number) = step;
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        self.record_step(executor, &StepRequest { lease: *lease, operation, number, is_concurrent, result: result.map(ToOwned::to_owned), delay: None }).await
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, StepRequest { lease, operation, number, is_concurrent, result, delay }: &StepRequest) -> Recorded {
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6, $7, $8)"));
        let recorded = recorded.bind(lease.id).bind(lease.delivery).bind(operation.kind).bind(&operation.name).bind(NonZero::<i64>::from(*number)).bind(is_concurrent);
        Ok(recorded.bind(result.as_deref().map(Json)).bind(*delay).fetch_one(executor).await?.map(|Json(value)| value))
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    // --- [REPORTS]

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

    // --- [MAINTENANCE]

    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> {
        let wait = sqlx::query_scalar::<_, jiff_sqlx::Span>(self.sql("SELECT jobs.maintain()")).fetch_one(executor).await?;
        Ok(Duration::try_from(wait.to_jiff()).unwrap_or(REQUEST_LIMIT))
    }

    pub(super) async fn keep_maintained(&self, pool: &PgPool) -> ! {
        loop {
            let next = ask(pool, REQUEST_LIMIT, async |connection| self.maintain(connection).await).await;
            sleep(next.unwrap_or(REQUEST_LIMIT)).await;
        }
    }
}
