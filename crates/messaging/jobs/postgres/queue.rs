use core::{fmt, marker::PhantomData, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::{
    PgConnection, PgExecutor, Transaction,
    postgres::PgBindIterExt,
    types::{Json, Text},
};
use uuid::Uuid;

use super::schema::{Schema, StoredQueue};
use super::statistics::Statistics;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, Jobs, Lease, NewJob, Occurrence, Records, Replay};
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [QUEUES]

pub struct Queue<'queue, M = Value, Kind = Jobs> {
    pub(super) schema: &'queue Schema,
    pub(super) name: &'queue str,
    holds: PhantomData<fn(&M, Kind)>,
}

pub type Stream<'stream, M = Value> = Queue<'stream, M, Records>;

impl<M, Kind> Clone for Queue<'_, M, Kind> {
    fn clone(&self) -> Self { *self }
}

impl<M, Kind> Copy for Queue<'_, M, Kind> {}

impl<M, Kind> fmt::Debug for Queue<'_, M, Kind> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Queue").field("schema", self.schema).field("name", &self.name).finish_non_exhaustive() }
}

impl<'queue, M, Kind> Queue<'queue, M, Kind> {
    const fn new(schema: &'queue Schema, name: &'queue str) -> Self { Self { schema, name, holds: PhantomData } }

    #[must_use]
    pub const fn typed<Typed>(self) -> Queue<'queue, Typed, Kind> { Queue::new(self.schema, self.name) }
}

#[derive(Debug, Clone, Copy)]
pub struct ConsumerGroup<'group> {
    stream: Stream<'group>,
    name: &'group str,
}

impl<'stream, M> Stream<'stream, M> {
    #[must_use]
    pub const fn group(self, name: &'stream str) -> ConsumerGroup<'stream> { ConsumerGroup { stream: self.typed(), name } }
}

// --- [DEAD_LETTERS]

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

impl DeadLetterEvent {
    #[must_use]
    pub const fn occurrence(&self) -> Occurrence { Occurrence { finished: self.finished, id: self.id } }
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

impl ConflictingMessage {
    #[must_use]
    pub const fn occurrence(&self) -> Occurrence { Occurrence { finished: self.conflicted_at, id: self.id } }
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

macro_rules! queries {
    ($($name:ident($($argument:ident: $type:ty),*) -> $answer:ty = $call:literal, [$($value:expr),*];)+) => {
        impl<M, Kind> Queue<'_, M, Kind> {$(
            pub async fn $name(self, executor: impl PgExecutor<'_>, $($argument: $type),*) -> Result<$answer, JobsError> {
                Ok(sqlx::query_scalar(self.schema.sql($call)).bind(self.name)$(.bind($value))*.fetch_one(executor).await?)
            }
        )+}
    };
}

queries! {
    pause(paused: bool) -> bool = "SELECT jobs.pause($1, $2)", [paused];
    retire() -> bool = "SELECT jobs.retire($1)", [];
    cancel(id: Uuid) -> bool = "SELECT jobs.cancel($1, $2)", [id];
    replay(letter: Occurrence) -> Replay = "SELECT jobs.replay($1, $2, $3)", [letter.id, jiff_sqlx::Timestamp::from(letter.finished)];
    release_dead(letter: Occurrence) -> bool = "SELECT jobs.release_dead($1, $2, $3)", [letter.id, jiff_sqlx::Timestamp::from(letter.finished)];
    discard_dead(letter: Occurrence) -> bool = "SELECT jobs.discard_dead($1, $2, $3)", [letter.id, jiff_sqlx::Timestamp::from(letter.finished)];
    resolve_conflict(id: Uuid, resolution: ConflictResolution) -> bool = "SELECT jobs.resolve_conflict($1, $2, $3::jobs.conflict_resolution)", [id, resolution];
    forget_destination() -> () = "SELECT jobs.forget_destination($1)", [];
}

impl Schema {
    #[must_use]
    pub const fn queue<'queue>(&'queue self, name: &'queue str) -> Queue<'queue> { Queue::new(self, name) }

    #[must_use]
    pub const fn stream<'stream>(&'stream self, name: &'stream str) -> Stream<'stream> { Queue::new(self, name) }

    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<BTreeMap<String, StoredQueue>, JobsError> {
        let Json(queues) = sqlx::query_scalar(self.sql("SELECT jobs.queues()")).fetch_one(executor).await?;
        Ok(queues)
    }

    pub async fn lock_queue_at(&self, transaction: &mut Transaction<'_, sqlx::Postgres>, address: &str) -> Result<Option<StoredQueue>, JobsError> {
        let find = "SELECT (SELECT q.name FROM jobs.queue q WHERE q.address = $1 AND (NOT q.retired OR jobs.holds_records(q)) FOR NO KEY UPDATE)";
        let name: Option<String> = sqlx::query_scalar(self.sql(find)).bind(address).fetch_one(&mut **transaction).await?;
        match name {
            Some(name) => self.queue(&name).find(&mut **transaction).await,
            None => Ok(None),
        }
    }

    pub async fn send_batch<'row, M: 'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob<M>)> + Clone + 'row) -> Result<Vec<Uuid>, JobsError> {
        let send = sqlx::query_scalar(self.sql("SELECT * FROM jobs.send_batch($1, $2, $3, $4, $5, $6, $7)"))
            .bind(jobs.clone().map(|(name, _)| name).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.key.as_ref().map(|key| key.name.as_str())).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
            .bind(jobs.clone().map(|(_, job)| Json(&job.headers)).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.key.as_ref().and_then(|key| key.retention).map(PositiveDuration::get)).bind_iter())
            .bind(jobs.map(|(_, job)| job.deadline.map(PositiveDuration::get)).bind_iter());
        Ok(send.fetch_all(executor).await?)
    }

    pub async fn complete(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?)
    }

    // --- [DEAD_LETTERS]

    pub async fn release_dead_letters<E>(
        &self,
        connection: &mut PgConnection,
        page: NonZero<u16>,
        accept: impl AsyncFn(&[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, E>,
    ) -> Result<Result<(), E>, JobsError> {
        let mut events = self.dead_letter_events(&mut *connection, page, None).await?;
        while let Some(last) = events.last() {
            match accept(&events).await {
                Ok(accepted) => self.release_events(&mut *connection, events.iter().filter(|event| accepted.contains(&event.id))).await?,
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
            .bind(after.map(|event| jiff_sqlx::Timestamp::from(event.finished)))
            .bind(after.map(|event| event.id));
        Ok(letters.fetch_all(executor).await?.into_iter().map(|Json(letter)| letter).collect())
    }

    async fn release_events<'row>(&self, executor: impl PgExecutor<'_>, events: impl Iterator<Item = &'row DeadLetterEvent> + Clone + 'row) -> Result<i64, JobsError> {
        let release = sqlx::query_scalar(self.sql("SELECT jobs.release_dead_batch($1, $2, $3)"))
            .bind(events.clone().map(|event| event.queue.as_str()).bind_iter())
            .bind(events.clone().map(|event| event.id).bind_iter())
            .bind(events.map(|event| jiff_sqlx::Timestamp::from(event.finished)).bind_iter());
        Ok(release.fetch_one(executor).await?)
    }
}

impl<M, Kind> Queue<'_, M, Kind> {
    pub async fn find(self, executor: impl PgExecutor<'_>) -> Result<Option<StoredQueue>, JobsError> {
        let stored: Option<Json<StoredQueue>> = sqlx::query_scalar(self.schema.sql("SELECT jobs.queues($1) -> $1::text")).bind(self.name).fetch_one(executor).await?;
        Ok(stored.map(|Json(queue)| queue))
    }

    pub async fn send(self, executor: impl PgExecutor<'_>, job: &NewJob<M, Kind>) -> Result<Uuid, JobsError> {
        let NewJob { payload, key, delay, deadline, headers, .. } = job;
        let (key, key_retention) = key.as_ref().map(|key| (key.name.as_str(), key.retention.map(PositiveDuration::get))).unzip();
        let send = sqlx::query_scalar(self.schema.sql("SELECT jobs.send($1, $2::json, $3, $4, $5, $6, $7)")).bind(self.name).bind(payload.get()).bind(key);
        Ok(send.bind(delay.map(PositiveDuration::get)).bind(Json(headers)).bind(key_retention.flatten()).bind(deadline.map(PositiveDuration::get)).fetch_one(executor).await?)
    }

    pub async fn statistics(self, executor: impl PgExecutor<'_>) -> Result<Statistics, JobsError> {
        let Json(statistics) = sqlx::query_scalar(self.schema.sql("SELECT jobs.statistics(q.name) FROM jobs.find_queue($1) q")).bind(self.name).fetch_one(executor).await?;
        Ok(statistics)
    }

    pub async fn status(self, executor: impl PgExecutor<'_>, id: Uuid) -> Result<Option<JobStatus>, JobsError> {
        let status = sqlx::query_scalar::<_, Option<Json<JobStatus>>>(self.schema.sql("SELECT jobs.status($1, $2)")).bind(self.name).bind(id);
        Ok(status.fetch_one(executor).await?.map(|Json(status)| status))
    }

    pub async fn dead_letters(self, executor: impl PgExecutor<'_>, filter: DeadLetterFilter) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after, key, group } = filter;
        let (after_at, after_id) = after.map(|Occurrence { finished, id }| (jiff_sqlx::Timestamp::from(finished), id)).unzip();
        let letters = sqlx::query_scalar(self.schema.sql("SELECT * FROM jobs.dead_letters($1, $2, $3, $4, $5, $6, $7)")).bind(self.name).bind(NonZero::<i32>::from(limit));
        let letters = letters.bind(cause.map(Text)).bind(after_at).bind(after_id).bind(key).bind(group).fetch_all(executor).await?;
        Ok(letters.into_iter().map(|Json(letter)| letter).collect())
    }

    pub async fn conflicts(self, executor: impl PgExecutor<'_>, limit: NonZero<u16>, after: Option<Occurrence>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let (at, id) = after.map(|Occurrence { finished, id }| (jiff_sqlx::Timestamp::from(finished), id)).unzip();
        let conflicts = sqlx::query_scalar(self.schema.sql("SELECT jobs.conflicts($1, $2, $3, $4)")).bind(self.name).bind(NonZero::<i32>::from(limit)).bind(at).bind(id);
        Ok(conflicts.fetch_all(executor).await?.into_iter().map(|Json(conflict)| conflict).collect())
    }

    async fn route(self, executor: impl PgExecutor<'_>, group: Option<&str>, version: &str) -> Result<u64, JobsError> {
        let routed = sqlx::query_scalar::<_, i64>(self.schema.sql("SELECT jobs.route_to_version($1, $2, $3)")).bind(self.name).bind(version).bind(group).fetch_one(executor).await?;
        Ok(routed.unsigned_abs())
    }
}

impl<M> Queue<'_, M> {
    pub async fn signal(self, executor: impl PgExecutor<'_>, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = sqlx::query_scalar::<_, i32>(self.schema.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(self.name).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).unwrap_or_default())
    }

    pub async fn route_to_version(self, executor: impl PgExecutor<'_>, version: &str) -> Result<u64, JobsError> { self.route(executor, None, version).await }
}

impl InitialPosition {
    pub(super) fn parameters(self) -> (bool, Option<i64>) {
        match self {
            Self::Start => (true, None),
            Self::End => (false, None),
            Self::At(position) => (false, Some(i64::try_from(position).unwrap_or(i64::MAX))),
        }
    }
}

impl ConsumerGroup<'_> {
    pub async fn seek(self, executor: impl PgExecutor<'_>, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.stream.schema.sql("SELECT jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))"));
        Ok(seek.bind(self.stream.name).bind(self.name).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn delete(self, executor: impl PgExecutor<'_>) -> Result<GroupChange, JobsError> {
        Ok(sqlx::query_scalar(self.stream.schema.sql("SELECT jobs.move_group($1, $2, NULL)")).bind(self.stream.name).bind(self.name).fetch_one(executor).await?)
    }

    pub async fn route_to_version(self, executor: impl PgExecutor<'_>, version: &str) -> Result<u64, JobsError> { self.stream.route(executor, Some(self.name), version).await }
}
