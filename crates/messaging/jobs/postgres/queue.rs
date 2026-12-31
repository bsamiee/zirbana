use core::{fmt, marker::PhantomData, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::Value;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::{
    PgConnection, PgExecutor, Transaction,
    types::{Json, Text},
};
use uuid::Uuid;

use super::ask;
use super::schema::{Schema, StoredQueue};
use super::statistics::Statistics;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobKey, JobStatus, Jobs, Lease, NewJob, Occurrence, Records, Replay};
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

    pub const fn typed<Typed>(self) -> Queue<'queue, Typed, Kind> { Queue::new(self.schema, self.name) }
}

#[derive(Serialize)]
#[serde(bound = "")]
struct Addressed<'row, M> {
    queue: &'row str,
    #[serde(flatten)]
    job: &'row NewJob<M>,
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
    ($($name:ident($($argument:ident: $type:ty),*) -> $answer:ty = $question:literal, [$($value:expr),*];)+) => {
        impl<M, Kind> Queue<'_, M, Kind> {$(
            pub async fn $name(self, executor: impl PgExecutor<'_>, $($argument: $type),*) -> Result<$answer, JobsError> {
                Ok(ask!(self.schema, executor, $question, self.name $(, $value)*))
            }
        )+}
    };
}

queries! {
    find() -> Option<StoredQueue> = "jobs.queues($1) -> $1", [];
    statistics() -> Statistics = "jobs.statistics((jobs.find_queue($1)).name)", [];
    status(id: Uuid) -> Option<JobStatus> = "jobs.status($1, $2)", [id];
    pause(paused: bool) -> bool = "jobs.pause($1, $2)", [paused];
    retire() -> bool = "jobs.retire($1)", [];
    cancel(id: Uuid) -> bool = "jobs.cancel($1, $2)", [id];
    dead_letters(filter: DeadLetterFilter) -> Vec<DeadLetter> = "array(SELECT jobs.dead_letters($1, $2, $3, $4, $5, $6, $7))",
        [NonZero::<i32>::from(filter.limit), filter.cause.map(Text), filter.after.map(Occurrence::finished_at), filter.after.map(|letter| letter.id), filter.key, filter.group];
    replay(letter: Occurrence) -> Replay = "jobs.replay($1, $2, $3)", [letter.id, letter.finished_at()];
    release_dead(letter: Occurrence) -> bool = "jobs.release_dead($1, $2, $3)", [letter.id, letter.finished_at()];
    discard_dead(letter: Occurrence) -> bool = "jobs.discard_dead($1, $2, $3)", [letter.id, letter.finished_at()];
    conflicts(limit: NonZero<u16>, after: Option<Occurrence>) -> Vec<ConflictingMessage> = "array(SELECT jobs.conflicts($1, $2, $3, $4))",
        [NonZero::<i32>::from(limit), after.map(Occurrence::finished_at), after.map(|message| message.id)];
    resolve_conflict(id: Uuid, resolution: ConflictResolution) -> bool = "jobs.resolve_conflict($1, $2, $3::jobs.conflict_resolution)", [id, resolution];
    route_to_version(version: &str, group: Option<&str>) -> u64 = "jobs.route_to_version($1, $2, $3)", [version, group];
    forget(route: Uuid) -> bool = "jobs.forget($1, $2)", [route];
}

impl Schema {
    pub const fn queue<'queue>(&'queue self, name: &'queue str) -> Queue<'queue> { Queue::new(self, name) }

    pub const fn stream<'stream>(&'stream self, name: &'stream str) -> Stream<'stream> { Queue::new(self, name) }

    pub async fn queues(&self, executor: impl PgExecutor<'_>) -> Result<BTreeMap<String, StoredQueue>, JobsError> { Ok(ask!(self, executor, "jobs.queues()")) }

    pub async fn lock_queue_at(&self, transaction: &mut Transaction<'_, sqlx::Postgres>, address: &str) -> Result<Option<StoredQueue>, JobsError> {
        let name: Option<String> = ask!(self, &mut **transaction, "(SELECT q.name FROM jobs.queue q WHERE q.address = $1 AND (NOT q.retired OR jobs.holds_records(q)) FOR NO KEY UPDATE)", address);
        match name {
            Some(name) => self.queue(&name).find(&mut **transaction).await,
            None => Ok(None),
        }
    }

    pub async fn send_batch<'row, M: 'row>(&self, executor: impl PgExecutor<'_>, jobs: impl IntoIterator<Item = (&'row str, &'row NewJob<M>)>) -> Result<Vec<Uuid>, JobsError> {
        let batch = serde_json::to_string(&jobs.into_iter().map(|(queue, job)| Addressed { queue, job }).collect::<Vec<_>>())?;
        Ok(ask!(self, executor, "array(SELECT jobs.send_batch($1::json))", batch))
    }

    pub async fn complete(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<bool, JobsError> { Ok(ask!(self, executor, "jobs.complete($1, $2)", lease.id, lease.delivery)) }

    pub async fn release_dead_letters<E>(
        &self,
        connection: &mut PgConnection,
        page: NonZero<u16>,
        accept: impl AsyncFn(&[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, E>,
    ) -> Result<Result<(), E>, JobsError> {
        let mut last = None::<DeadLetterEvent>;
        loop {
            let after = last.as_ref().map(Json);
            let mut events: Vec<DeadLetterEvent> = ask!(self, &mut *connection, "array(SELECT jobs.dead_letter_events($1, $2))", NonZero::<i32>::from(page), after);
            if events.is_empty() {
                break Ok(Ok(()));
            }
            let accepted = match accept(&events).await {
                Ok(accepted) => accepted,
                Err(refusal) => break Ok(Err(refusal)),
            };
            let released = events.iter().filter(|event| accepted.contains(&event.id)).collect::<Vec<_>>();
            let IgnoredAny = ask!(self, &mut *connection, "jobs.release_dead_batch($1)", Json(released));
            last = events.pop();
        }
    }
}

impl Occurrence {
    fn finished_at(self) -> jiff_sqlx::Timestamp { self.finished.into() }
}

impl<M, Kind> Queue<'_, M, Kind> {
    pub async fn send(self, executor: impl PgExecutor<'_>, job: &NewJob<M, Kind>) -> Result<Uuid, JobsError> {
        let NewJob { payload, key, delay, deadline, headers, .. } = job;
        let (key, retention) = key.as_ref().map(|JobKey { name, retention }| (name.as_str(), retention.map(PositiveDuration::get))).unzip();
        let (delay, retention, deadline) = (delay.map(PositiveDuration::get), retention.flatten(), deadline.map(PositiveDuration::get));
        Ok(ask!(self.schema, executor, "jobs.send($1, $2::json, $3, $4, $5, $6, $7)", self.name, payload.get(), key, delay, Json(headers), retention, deadline))
    }
}

impl<M> Queue<'_, M> {
    pub async fn signal(self, executor: impl PgExecutor<'_>, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        Ok(ask!(self.schema, executor, "jobs.signal($1, $2, $3::json)", self.name, name, to_raw_value(payload)?.get()))
    }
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

impl<M> Stream<'_, M> {
    pub async fn seek_group(self, executor: impl PgExecutor<'_>, group: &str, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        Ok(ask!(self.schema, executor, "jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))", self.name, group, from_start, position))
    }

    pub async fn delete_group(self, executor: impl PgExecutor<'_>, group: &str) -> Result<GroupChange, JobsError> { Ok(ask!(self.schema, executor, "jobs.move_group($1, $2, NULL)", self.name, group)) }
}
