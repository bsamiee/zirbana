use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{FromRow, PgExecutor, PgPool};
use tokio::time::sleep;
use uuid::Uuid;

use super::queue::{Attempt, parse_lease};
use super::relay::{ConflictResolution, ConflictingMessage};
use super::schema::Schema;
use super::{REQUEST_LIMIT, bounded};
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, InitialPosition, JobStatus, Lease, NewJob, Replay, StreamOrigin};
use crate::workflow::OperationKind;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn send(&self, executor: impl PgExecutor<'_>, queue: &str, job: &NewJob) -> Result<String, JobsError> {
        let NewJob { payload, key, delay, headers } = job;
        let send = sqlx::query_scalar::<_, Uuid>(self.sql("SELECT jobs.send($1, $2::json, $3, $4, $5)")).bind(queue).bind(payload.get()).bind(key.as_deref());
        Ok(send.bind(delay.map(PositiveDuration::get)).bind(Json(headers)).fetch_one(executor).await?.to_string())
    }

    pub async fn send_batch<'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<String>, JobsError> {
        let send = sqlx::query_scalar::<_, Uuid>(self.sql(
            "SELECT jobs.send(s.name, s.message::json, s.key, s.delay, s.headers) \
             FROM unnest($1::text[], $2::text[], $3::text[], $4::interval[], $5::jsonb[]) \
             WITH ORDINALITY AS s (name, message, key, delay, headers, n) ORDER BY s.n",
        ))
        .bind(jobs.clone().map(|(name, _)| name).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.key.as_deref()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
        .bind(jobs.map(|(_, job)| Json(&job.headers)).bind_iter());
        Ok(send.fetch_all(executor).await?.into_iter().map(|id| id.to_string()).collect())
    }

    pub async fn signal(&self, executor: impl PgExecutor<'_>, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = sqlx::query_scalar::<_, i32>(self.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).unwrap_or_default())
    }

    // --- [DELIVERIES]

    pub async fn complete(&self, executor: impl PgExecutor<'_>, id: &str, delivery: &str) -> Result<bool, JobsError> {
        let (id, delivery) = parse_lease(id, delivery)?;
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(id).bind(delivery).fetch_one(executor).await?)
    }

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, name: &str, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        self.record_step(executor, lease, (OperationKind::Step, name), result, None).await
    }

    pub(super) async fn record_step(
        &self,
        executor: impl PgExecutor<'_>,
        lease: &Lease,
        (kind, name): (OperationKind, &str),
        result: Option<&RawValue>,
        delay: Option<PositiveDuration>,
    ) -> Result<Option<Box<RawValue>>, JobsError> {
        let (id, delivery) = parse_lease(&lease.id, &lease.delivery)?;
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6)")).bind(id).bind(delivery).bind(kind);
        Ok(recorded.bind(name).bind(result.map(Json)).bind(delay.map(PositiveDuration::get)).fetch_one(executor).await?.map(|Json(value)| value))
    }

    pub(super) async fn open_operation(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<(), JobsError> {
        let (id, delivery) = parse_lease(&lease.id, &lease.delivery)?;
        let opened = sqlx::query(self.sql("SELECT jobs.set_operation_context(j.id, j.replayed + 1) FROM jobs.job j WHERE j.id = $1 AND j.delivery = $2")).bind(id).bind(delivery);
        opened.fetch_optional(executor).await?.map(drop).ok_or_else(|| JobsError::LeaseLost { id: lease.id.clone(), delivery: lease.delivery.clone() })
    }

    // --- [JOBS]

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<Option<JobStatus>, JobsError> {
        let Ok(id) = id.parse::<Uuid>() else { return Ok(None) };
        let row = sqlx::query_as::<_, (bool, bool, Option<jiff_sqlx::Timestamp>, Option<DeadLetterCause>)>(
            self.sql("SELECT cancelled, coalesce(lease_until > clock_timestamp(), false), finished_at, dead_cause::text FROM jobs.job WHERE queue = $1 AND id = $2"),
        );
        Ok(row.bind(queue).bind(id).fetch_optional(executor).await?.map(|(cancelled, leased, at, cause)| match (at.map(jiff_sqlx::Timestamp::to_jiff), cause) {
            (None, _) => JobStatus::Pending { leased },
            (Some(at), _) if cancelled => JobStatus::Cancelled { at },
            (Some(at), Some(cause)) => JobStatus::Failed { at, cause },
            (Some(at), None) => JobStatus::Completed { at },
        }))
    }

    pub async fn cancel(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<bool, JobsError> {
        let Ok(id) = id.parse::<Uuid>() else { return Ok(false) };
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.cancel($1, $2)")).bind(queue).bind(id).fetch_one(executor).await?)
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, name: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        #[derive(FromRow)]
        struct Row {
            id: Uuid,
            #[sqlx(try_from = "i32")]
            attempt: Attempt,
            cause: DeadLetterCause,
            enqueued: jiff_sqlx::Timestamp,
            finished: jiff_sqlx::Timestamp,
            headers: Json<BTreeMap<String, String>>,
            payload: Box<RawValue>,
            stream_group: Option<String>,
            stream_position: Option<i64>,
        }
        let DeadLetterFilter { limit, cause: wanted, after } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id.parse::<Uuid>().unwrap_or_default())).unzip();
        let letters = sqlx::query_as::<_, Row>(self.sql("SELECT * FROM jobs.dead_letters($1, $2, $3, $4, $5)")).bind(name).bind(NonZero::<i32>::from(limit)).bind(wanted);
        let letter = |Row { id, attempt: Attempt(attempt), cause, enqueued, finished, headers: Json(headers), payload, stream_group, stream_position }| DeadLetter {
            id: id.to_string(),
            attempt,
            cause,
            enqueued: enqueued.to_jiff(),
            finished: finished.to_jiff(),
            headers,
            payload,
            stream: stream_group.zip(stream_position).map(|(group, position)| StreamOrigin { group, position }),
        };
        Ok(letters.bind(after_at).bind(after_id).fetch_all(executor).await?.into_iter().map(letter).collect())
    }

    pub async fn replay(&self, executor: impl PgExecutor<'_>, id: &str) -> Result<Replay, JobsError> {
        let Ok(id) = id.parse::<Uuid>() else { return Ok(Replay::Unavailable) };
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.replay($1)")).bind(id).fetch_one(executor).await?)
    }

    pub async fn discard_dead(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<bool, JobsError> {
        let Ok(id) = id.parse::<Uuid>() else { return Ok(false) };
        Ok(sqlx::query(self.sql("DELETE FROM jobs.job WHERE queue = $1 AND id = $2 AND state = 'dead'")).bind(queue).bind(id).execute(executor).await?.rows_affected() != 0)
    }

    // --- [QUEUES]

    pub async fn pause(&self, executor: impl PgExecutor<'_>, queue: &str, paused: bool) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.pause($1, $2)")).bind(queue).bind(paused).fetch_one(executor).await?)
    }

    pub async fn route_to_version(&self, executor: impl PgExecutor<'_>, queue: &str, version: &str) -> Result<(), JobsError> {
        sqlx::query(self.sql("SELECT jobs.route_to_version($1, $2)")).bind(queue).bind(version).execute(executor).await?;
        Ok(())
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<bool, JobsError> {
        let (from_start, position) = target.parameters();
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.seek($1, $2, $3, $4)")).bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn delete_group(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.delete_group($1, $2)")).bind(stream).bind(group).fetch_one(executor).await?)
    }

    // --- [MAINTENANCE]

    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> {
        let seconds = sqlx::query_scalar::<_, f64>(self.sql("SELECT extract(epoch FROM jobs.maintain())::float8")).fetch_one(executor).await?;
        Ok(Duration::try_from_secs_f64(seconds).unwrap_or(REQUEST_LIMIT))
    }

    pub(super) async fn keep_maintained(&self, pool: &PgPool) -> ! {
        loop {
            let next = bounded(self.maintain(pool)).await.unwrap_or_else(|error| {
                tracing::warn!(schema = %self, %error, "Job maintenance interrupted");
                REQUEST_LIMIT
            });
            sleep(next).await;
        }
    }

    // --- [CONFLICTS]

    pub async fn conflicts(&self, executor: impl PgExecutor<'_>, queue: &str, limit: NonZero<u16>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let conflicts = sqlx::query_as(self.sql(
            "SELECT id, queue, signal, key, sent_at, conflicted_at, message AS payload FROM jobs.outbox
             WHERE queue = $1 AND conflicted_at IS NOT NULL ORDER BY conflicted_at, id LIMIT $2",
        ));
        Ok(conflicts.bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(executor).await?)
    }

    pub async fn resolve_conflict(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid, resolution: ConflictResolution) -> Result<bool, JobsError> {
        let resolve = self.sql(match resolution {
            ConflictResolution::Requeue =>
                "WITH requeued AS (UPDATE jobs.outbox SET conflicted_at = NULL, accepted_position = NULL WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL RETURNING queue)
                 SELECT jobs.notify_relay(queue) FROM requeued",
            ConflictResolution::Discard =>
                "UPDATE jobs.outbox SET acknowledged_at = clock_timestamp(), conflicted_at = NULL, accepted_position = NULL WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL",
        });
        Ok(sqlx::query(resolve).bind(queue).bind(id).execute(executor).await?.rows_affected() != 0)
    }
}
