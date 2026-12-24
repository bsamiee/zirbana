use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::{Postgres, commit_within, is_unanswered, timed_out};
use crate::errors::JobsError;
use crate::job::{DeadLetterCause, Envelope, InitialPosition, Lease};
use crate::worker::WorkerConfig;
use crate::worker::driver::Store;
use crate::worker::state_machine::{Disposition, LeaseStatus, Request, Response, Settlement};
use crate::workflow::{HandlerRequest, HandlerResponse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct QueueConsumer {
    postgres: Postgres,
    target: Target,
    poll_interval: Duration,
    lease: Duration,
}

#[derive(Debug)]
pub(super) struct Target {
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
    pub(super) version: Option<String>,
}

#[derive(Debug, FromRow)]
struct Leased {
    id: Uuid,
    delivery: Uuid,
    #[sqlx(try_from = "i32")]
    attempt: Attempt,
    enqueued_at: jiff_sqlx::Timestamp,
    headers: Json<BTreeMap<String, String>>,
    message: Box<RawValue>,
    stream_position: Option<i64>,
}

#[derive(Debug)]
pub(super) struct Attempt(pub(super) NonZero<u32>);

impl TryFrom<i32> for Attempt {
    type Error = core::num::TryFromIntError;

    fn try_from(count: i32) -> Result<Self, Self::Error> { NonZero::try_from(u32::try_from(count)?).map(Self) }
}

impl From<Leased> for Envelope {
    fn from(Leased { id, delivery, attempt: Attempt(attempt), enqueued_at, headers: Json(headers), message, stream_position }: Leased) -> Self {
        Self { lease: Lease { id: id.to_string(), delivery: delivery.to_string(), attempt }, enqueued: enqueued_at.to_jiff(), position: stream_position, headers, payload: message }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Store for QueueConsumer {
    fn execute(self: Arc<Self>, request: Request, _: Instant, _: Timestamp) -> BoxFuture<'static, Result<Response, JobsError>> { Box::pin(async move { self.answer(request).await }) }

    fn handle(self: Arc<Self>, request: HandlerRequest, _: Instant) -> BoxFuture<'static, Result<HandlerResponse, JobsError>> {
        Box::pin(async move { self.run(async |connection| self.postgres.schema().handle(connection, &request).await).await })
    }

    fn postgres(&self) -> Option<Postgres> { Some(self.postgres.clone()) }
}

impl QueueConsumer {
    pub(super) const fn new(postgres: Postgres, target: Target, config: &WorkerConfig) -> Self { Self { postgres, target, poll_interval: config.poll_interval.get(), lease: config.lease.get() } }

    async fn answer(&self, request: Request) -> Result<Response, JobsError> {
        match request {
            Request::Lease { count, duration, attempts } => self.lease(count, duration, attempts).await,
            Request::Renew { at, leases, duration } => {
                let (ids, deliveries) = leases.iter().map(lease_ids).collect::<Result<(Vec<_>, Vec<_>), _>>()?;
                let renewing = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.renew($1, $2, $3)::text")).bind(ids).bind(deliveries).bind(duration);
                let statuses = self.run(async |connection| Ok(renewing.fetch_all(connection).await?)).await?;
                Ok(Response::Renewed { at, statuses: iter::zip(leases, statuses).collect() })
            }
            Request::Settle { settlements } => {
                let (ids, deliveries) = settlements.iter().map(|settlement| lease_ids(&settlement.lease)).collect::<Result<(Vec<_>, Vec<_>), _>>()?;
                let settling = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.settle($1, $2, $3::text[], $4::interval[])::text"))
                    .bind(ids)
                    .bind(deliveries)
                    .bind(settlements.iter().map(|settlement| parameters(settlement).0).bind_iter())
                    .bind(settlements.iter().map(|settlement| parameters(settlement).1).bind_iter());
                let statuses = self.run(async |connection| Ok(settling.fetch_all(connection).await?)).await?;
                Ok(Response::Settled(iter::zip(settlements, statuses).collect()))
            }
            Request::EnqueueScheduled { name, slot, first } => {
                let invocation = match &name {
                    None => "SELECT jobs.enqueue_scheduled($1, $2, $3)",
                    Some(_) => "SELECT jobs.enqueue_scheduled($1, $2, $3, $4)",
                };
                let enqueuing = sqlx::query_scalar::<_, jiff_sqlx::Timestamp>(self.postgres.schema().sql(invocation));
                let enqueuing = enqueuing.bind(&self.target.name).bind(jiff_sqlx::Timestamp::from(slot)).bind(first);
                let enqueuing = match name {
                    None => enqueuing,
                    Some(name) => enqueuing.bind(name),
                };
                Ok(Response::Scheduled { last: self.run(async |connection| Ok(enqueuing.fetch_one(connection).await?)).await?.to_jiff() })
            }
        }
    }

    async fn lease(&self, count: NonZero<u16>, duration: Duration, attempts: NonZero<u32>) -> Result<Response, JobsError> {
        let (schema, Target { name, group, version }) = (self.postgres.schema(), &self.target);
        let leasing = sqlx::query_as::<_, Leased>(schema.sql(match group {
            None => "SELECT * FROM jobs.lease($1, $2, $3, $4, $5)",
            Some(_) => "SELECT * FROM jobs.lease_records($1, $6, $2, $3, $4, $5, $7, $8)",
        }));
        let leasing = leasing.bind(name).bind(i32::try_from(attempts.get()).unwrap_or(i32::MAX)).bind(NonZero::<i32>::from(count)).bind(duration).bind(version.as_deref());
        let leasing = match group {
            None => leasing,
            Some((group, from)) => {
                let (from_start, position) = from.parameters();
                leasing.bind(group).bind(from_start).bind(position)
            }
        };
        let deadline = Instant::now() + duration;
        let (leased, next) = self
            .run(async |connection| {
                let leased = leasing.fetch_all(&mut *connection).await?;
                let waiting = sqlx::query_as::<_, (Option<i64>, bool)>(schema.sql("SELECT due, unread FROM jobs.next_visible($1, $2, $3)"));
                let waiting = waiting.bind(name).bind(version.as_deref()).bind(group.as_ref().map_or("", |(group, _)| group));
                let next = if leased.is_empty() { waiting.fetch_optional(connection).await? } else { None };
                Ok((leased, next))
            })
            .await?;
        let now = Instant::now();
        let due = next.and_then(|(due, unread)| if unread { Some(Duration::ZERO) } else { due.map(|due| u64::try_from(due).map_or(self.poll_interval, Duration::from_micros)) });
        let polled = (!self.postgres.hears(name)).then_some(self.poll_interval);
        let again = due.into_iter().chain(polled).min().map(|wait| now + wait);
        Ok(Response::Leased { envelopes: leased.into_iter().map(Envelope::from).collect(), deadline, again })
    }

    async fn run<T>(&self, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, JobsError> {
        let millis = |limit: Duration| limit.as_millis().clamp(1, i32::MAX.cast_unsigned().into());
        let (lock, statement) = (millis(self.poll_interval.min(self.lease / 4)), millis(self.lease / 2));
        let begin = AssertSqlSafe(format!("BEGIN; SET LOCAL lock_timeout = '{lock}ms'; SET LOCAL statement_timeout = '{statement}ms'"));
        let until = Instant::now() + self.lease;
        let mut connection = timeout_at(until, self.postgres.pool().acquire()).await.map_err(timed_out)??;
        let answer = async {
            let mut transaction = timeout_at(until, connection.begin_with(begin)).await.map_err(timed_out)??;
            let answered = timeout_at(until, call(&mut transaction)).await.map_err(timed_out)??;
            commit_within(transaction, until.saturating_duration_since(Instant::now())).await?;
            Ok(answered)
        };
        let answer = answer.await;
        if let Err(JobsError::Store { source, .. } | JobsError::CommitUnknown { source }) = &answer
            && is_unanswered(source)
        {
            connection.close_on_drop();
        }
        answer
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

const fn parameters(settlement: &Settlement) -> (&'static str, Option<Duration>) {
    match settlement.disposition {
        Disposition::Done => ("done", None),
        Disposition::Retry(delay) => ("retry", Some(delay)),
        Disposition::Release => ("release", None),
        Disposition::Dead(DeadLetterCause::Failed) => ("failed", None),
        Disposition::Dead(DeadLetterCause::Attempts) => ("attempts", None),
        Disposition::Dead(DeadLetterCause::Diverged) => ("diverged", None),
    }
}

fn lease_ids(lease: &Lease) -> Result<(Uuid, Uuid), JobsError> { parse_lease(&lease.id, &lease.delivery) }

pub(super) fn parse_lease(id: &str, delivery: &str) -> Result<(Uuid, Uuid), JobsError> {
    id.parse().ok().zip(delivery.parse().ok()).ok_or_else(|| JobsError::LeaseLost { id: id.to_owned(), delivery: delivery.to_owned() })
}
