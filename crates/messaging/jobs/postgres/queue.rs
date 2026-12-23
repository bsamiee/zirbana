use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{FromRow, PgExecutor};
use tokio::time::Instant;

use super::consumer_group::ConsumerGroupMember;
use super::schema::Schema;
use super::{Postgres, TimeLimits};
use crate::dead_letters::{DeadLetter, DeadLetterCause, DeadLetterFilter, Replay};
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{Envelope, JobStatus, Lease};
use crate::stream::StreamOrigin;
use crate::worker::WorkerConfig;
use crate::worker::state_machine::{LeaseStatus, POLL_INTERVAL, Request, Response, Settlement};
use crate::workflow::{HandlerRequest, HandlerResponse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct QueueConsumer {
    postgres: Postgres,
    target: Arc<Target>,
    poll_interval: Duration,
    limits: TimeLimits,
}

#[derive(Debug)]
pub(super) enum Target {
    Queue { name: String, version: Option<String> },
    Stream(Box<ConsumerGroupMember>),
}

impl Target {
    pub(super) fn name(&self) -> &str {
        match self {
            Self::Queue { name, version: _ } => name,
            Self::Stream(group) => group.stream(),
        }
    }
}

#[derive(Debug, FromRow)]
pub(super) struct Leased {
    id: uuid::Uuid,
    delivery: uuid::Uuid,
    attempt: NonZero<i32>,
    enqueued_at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    message: Box<RawValue>,
}

impl TryFrom<Leased> for Envelope {
    type Error = sqlx::Error;

    fn try_from(value: Leased) -> Result<Self, Self::Error> {
        let Leased { id, delivery, attempt, enqueued_at, headers: Json(headers), message } = value;
        Ok(Self { lease: Lease { id: id.to_string(), delivery: delivery.to_string(), attempt: counted(attempt)? }, enqueued: enqueued_at.to_jiff(), position: None, headers, payload: message })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DELIVERY]

impl QueueConsumer {
    pub(super) fn new(postgres: Postgres, target: Target, config: &WorkerConfig) -> Self {
        Self { postgres, target: Arc::new(target), poll_interval: config.poll_interval.map_or(POLL_INTERVAL, PositiveDuration::get), limits: TimeLimits::from_config(config) }
    }

    pub(crate) const fn postgres(&self) -> &Postgres { &self.postgres }

    pub(crate) async fn execute(&self, request: Request) -> Result<Response, JobsError> {
        match request {
            Request::Lease { count, duration, attempts } => {
                let (envelopes, deadline) = self.lease(count, duration, attempts.get()).await?;
                let again = envelopes.is_empty().then(|| Instant::now() + self.poll_interval);
                Ok(Response::Leased { envelopes, again, deadline: Some(deadline) })
            }
            Request::Renew { at, leases, duration } => Ok(Response::Renewed { at, statuses: self.renew(leases, duration).await? }),
            Request::Settle { settlements } => self.settle(settlements).await.map(Response::Settled),
            Request::EnqueueScheduled { slot, first } => self.enqueue_scheduled(slot, first).await,
            Request::Release => self.release().await.map(|()| Response::Released),
        }
    }

    async fn lease(&self, count: NonZero<u16>, duration: Duration, attempts: u32) -> Result<(Vec<Envelope>, Instant), JobsError> {
        let pool = self.postgres.pool();
        match &*self.target {
            Target::Queue { name, version } => {
                let statement = "SELECT id, delivery, attempt, enqueued_at, headers, message FROM jobs.lease($1, $2, $3, $4, $5)";
                let leasing = sqlx::query_as::<_, Leased>(self.postgres.schema().sql(statement))
                    .bind(name)
                    .bind(attempts.cast_signed())
                    .bind(NonZero::<i32>::from(count))
                    .bind(duration)
                    .bind(version.as_deref());
                let deadline = Instant::now() + duration;
                let leased = self.limits.run(pool, async |connection| leasing.fetch_all(connection).await).await?;
                Ok((leased.into_iter().map(Envelope::try_from).collect::<Result<_, _>>()?, deadline))
            }
            Target::Stream(group) => group.lease(pool, count, attempts, duration).await,
        }
    }

    async fn renew(&self, leases: Vec<Lease>, duration: Duration) -> Result<Vec<(Lease, LeaseStatus)>, JobsError> {
        let pool = self.postgres.pool();
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let identities = leases.iter().map(lease_ids).collect::<Result<Vec<_>, _>>()?;
                let renewing = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.renew($1::uuid[], $2::uuid[], $3)::text"))
                    .bind(identities.iter().map(|&(id, _)| id).bind_iter())
                    .bind(identities.iter().map(|&(_, delivery)| delivery).bind_iter())
                    .bind(duration);
                let statuses = self.limits.run(pool, async |connection| renewing.fetch_all(connection).await).await?;
                Ok(iter::zip(leases, statuses).collect())
            }
            Target::Stream(group) => group.renew(pool, leases, duration).await,
        }
    }

    async fn settle(&self, settlements: Vec<Settlement>) -> Result<Vec<(Settlement, LeaseStatus)>, JobsError> {
        let pool = self.postgres.pool();
        match &*self.target {
            Target::Queue { name: _, version: _ } => {
                let identities = settlements.iter().map(|item| lease_ids(&item.lease)).collect::<Result<Vec<_>, _>>()?;
                let settling = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.settle($1::uuid[], $2::uuid[], $3::text[], $4::interval[])::text"))
                    .bind(identities.iter().map(|&(id, _)| id).bind_iter())
                    .bind(identities.iter().map(|&(_, delivery)| delivery).bind_iter())
                    .bind(settlements.iter().map(|item| item.disposition.parameters().0).bind_iter())
                    .bind(settlements.iter().map(|item| item.disposition.parameters().1).bind_iter());
                let statuses = self.limits.run(pool, async |connection| settling.fetch_all(connection).await).await?;
                Ok(iter::zip(settlements, statuses).collect())
            }
            Target::Stream(group) => group.settle(pool, settlements).await,
        }
    }

    async fn release(&self) -> Result<(), JobsError> {
        match &*self.target {
            Target::Queue { name: _, version: _ } => Ok(()),
            Target::Stream(group) => group.release(self.postgres.pool()).await,
        }
    }

    async fn enqueue_scheduled(&self, slot: Timestamp, first: bool) -> Result<Response, JobsError> {
        let enqueuing = sqlx::query_scalar::<_, jiff_sqlx::Timestamp>(self.postgres.schema().sql("SELECT jobs.enqueue_scheduled($1, $2, $3)"));
        let enqueuing = enqueuing.bind(self.target.name()).bind(jiff_sqlx::Timestamp::from(slot)).bind(first);
        let last = self.limits.run(self.postgres.pool(), async |connection| enqueuing.fetch_one(connection).await).await?;
        Ok(Response::Scheduled { last: last.to_jiff() })
    }

    pub(crate) async fn handle(&self, request: &HandlerRequest) -> Result<HandlerResponse, JobsError> {
        match (&*self.target, request) {
            (Target::Stream(_), HandlerRequest::Step { .. } | HandlerRequest::Sleep { .. } | HandlerRequest::Wait { .. }) =>
                Err(JobsError::UnsupportedOperation { operation: "record workflow operations" }),
            _ => self.limits.run(self.postgres.pool(), async |connection| self.postgres.schema().handle(connection, request).await).await,
        }
    }
}

// --- [ADMINISTRATION]

impl Postgres {
    pub async fn status(&self, queue: &str, id: &str) -> Result<Option<JobStatus>, JobsError> {
        let row = sqlx::query_as::<_, (bool, bool, Option<jiff_sqlx::Timestamp>, Option<DeadLetterCause>)>(
            self.schema().sql("SELECT cancelled, coalesce(lease_until > clock_timestamp(), false), finished_at, dead_cause::text FROM jobs.job WHERE queue = $1 AND id = $2"),
        )
        .bind(queue)
        .bind(parse_id(id)?)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|(cancelled, leased, at, cause)| match (cancelled, at, cause) {
            (true, Some(at), _) => JobStatus::Cancelled { at: at.to_jiff() },
            (false, Some(at), Some(cause)) => JobStatus::Failed { at: at.to_jiff(), cause },
            (false, Some(at), None) => JobStatus::Completed { at: at.to_jiff() },
            (_, None, _) => JobStatus::Pending { leased },
        }))
    }

    pub async fn cancel(&self, queue: &str, id: &str) -> Result<bool, JobsError> {
        let cancel = sqlx::query(self.schema().sql(
            "UPDATE jobs.job SET state = 'done', cancelled = true, finished_at = clock_timestamp(), delivery = NULL, lease_until = NULL
             WHERE queue = $1 AND id = $2 AND state = 'waiting'",
        ))
        .bind(queue)
        .bind(parse_id(id)?);
        Ok(TimeLimits::default().run(self.pool(), async |connection| cancel.execute(connection).await).await?.rows_affected() != 0)
    }

    pub async fn pause(&self, queue: &str, paused: bool) -> Result<bool, JobsError> {
        let change = sqlx::query(self.schema().sql("UPDATE jobs.queue SET paused = $2 WHERE name = $1 AND remote_app IS NULL AND NOT stream AND paused IS DISTINCT FROM $2")).bind(queue).bind(paused);
        let changed = TimeLimits::default().run(self.pool(), async |connection| change.execute(connection).await).await?.rows_affected() != 0;
        changed.then(|| self.0.subscriptions.notify(queue));
        Ok(changed)
    }

    pub async fn dead_letters(&self, queue: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> { self.schema().dead_letters(self.pool(), queue, filter).await }

    pub async fn replay(&self, id: &str) -> Result<Replay, JobsError> { self.schema().replay(self.pool(), id).await }

    pub async fn discard_dead(&self, queue: &str, id: &str) -> Result<bool, JobsError> {
        let discard = sqlx::query(self.schema().sql("DELETE FROM jobs.job WHERE queue = $1 AND id = $2 AND state = 'dead'")).bind(queue).bind(parse_id(id)?);
        Ok(TimeLimits::default().run(self.pool(), async |connection| discard.execute(connection).await).await?.rows_affected() != 0)
    }
}

// --- [TRANSACTIONS]

impl Schema {
    pub async fn complete<'executor>(&self, executor: impl PgExecutor<'executor>, id: &str, delivery: &str) -> Result<(), JobsError> {
        let (id, delivery) = parse_lease(id, delivery)?;
        sqlx::query(self.sql("SELECT jobs.complete($1, $2)")).bind(id).bind(delivery).execute(executor).await?;
        Ok(())
    }

    pub async fn dead_letters<'executor>(&self, executor: impl PgExecutor<'executor>, name: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        #[derive(FromRow)]
        struct Row {
            id: uuid::Uuid,
            attempt: NonZero<i32>,
            cause: DeadLetterCause,
            enqueued: jiff_sqlx::Timestamp,
            finished: jiff_sqlx::Timestamp,
            headers: Json<BTreeMap<String, String>>,
            payload: Box<RawValue>,
            stream_group: Option<String>,
            stream_position: Option<i64>,
        }
        let DeadLetterFilter { limit, cause, after } = filter.into();
        let after = after.map(|(at, id)| parse_id(&id).map(|id| (jiff_sqlx::Timestamp::from(at), id))).transpose()?;
        sqlx::query_as::<_, Row>(self.sql("SELECT * FROM jobs.dead_letters($1, $2, $3, $4, $5)"))
            .bind(name)
            .bind(NonZero::<i32>::from(limit))
            .bind(cause)
            .bind(after.as_ref().map(|(at, _)| *at))
            .bind(after.map(|(_, id)| id))
            .fetch_all(executor)
            .await?
            .into_iter()
            .map(|Row { id, attempt, cause, enqueued, finished, headers: Json(headers), payload, stream_group, stream_position }| {
                Ok(DeadLetter {
                    id: id.to_string(),
                    attempt: counted(attempt)?,
                    cause,
                    enqueued: enqueued.to_jiff(),
                    finished: finished.to_jiff(),
                    headers,
                    payload,
                    stream: stream_group.zip(stream_position).map(|(group, position)| StreamOrigin { group, position }),
                })
            })
            .collect()
    }

    pub async fn replay<'executor>(&self, executor: impl PgExecutor<'executor>, id: &str) -> Result<Replay, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.replay($1)")).bind(parse_id(id)?).fetch_one(executor).await?)
    }
}

fn parse_id(id: &str) -> Result<uuid::Uuid, JobsError> { id.parse().map_err(|source| JobsError::JobIdentity { id: id.to_owned(), source }) }

pub(super) fn parse_lease(id: &str, delivery: &str) -> Result<(uuid::Uuid, uuid::Uuid), JobsError> {
    id.parse().ok().zip(delivery.parse().ok()).ok_or_else(|| JobsError::LeaseLost { id: id.to_owned(), delivery: delivery.to_owned() })
}

fn lease_ids(lease: &Lease) -> Result<(uuid::Uuid, uuid::Uuid), JobsError> { parse_lease(&lease.id, &lease.delivery) }

fn counted(attempt: NonZero<i32>) -> Result<NonZero<u32>, sqlx::Error> { NonZero::<u32>::try_from(attempt).map_err(|source| sqlx::Error::Decode(Box::new(source))) }
