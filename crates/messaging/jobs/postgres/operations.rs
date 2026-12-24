use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{FromRow, PgExecutor};
use uuid::Uuid;

use super::queue::{Attempt, parse_lease};
use super::relay::{ConflictResolution, ConflictingMessage};
use super::schema::Schema;
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, InitialPosition, JobStatus, NewJob, Replay, StreamOrigin, sender_context};
use crate::statistics::{ConsumerGroup, Outbox, Queue, Snapshot};
use crate::workflow::{HandlerRequest, HandlerResponse, SignalResult, idempotency_key};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn send(&self, executor: impl PgExecutor<'_>, queue: &str, job: &NewJob) -> Result<String, JobsError> {
        let NewJob { payload, key, delay, .. } = job;
        let send = sqlx::query_scalar::<_, Uuid>(self.sql("SELECT jobs.send($1, $2::json, $3, $4, $5)")).bind(queue).bind(payload.get()).bind(key.as_deref());
        Ok(send.bind(delay.map(PositiveDuration::get)).bind(Json(job.sender_headers(&sender_context()))).fetch_one(executor).await?.to_string())
    }

    pub async fn send_batch<'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<String>, JobsError> {
        let sender = sender_context();
        let send = sqlx::query_scalar::<_, Uuid>(self.sql(
            "SELECT jobs.send(s.name, s.message::json, s.key, s.delay, s.headers) \
             FROM unnest($1::text[], $2::text[], $3::text[], $4::interval[], $5::jsonb[]) \
             WITH ORDINALITY AS s (name, message, key, delay, headers, n) ORDER BY s.n",
        ))
        .bind(jobs.clone().map(|(name, _)| name).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.key.as_deref()).bind_iter())
        .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
        .bind(jobs.map(|(_, job)| Json(job.sender_headers(&sender))).bind_iter());
        Ok(send.fetch_all(executor).await?.into_iter().map(|id| id.to_string()).collect())
    }

    pub async fn signal(&self, executor: impl PgExecutor<'_>, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        self.signal_raw(executor, queue, name, &to_raw_value(payload)?).await
    }

    async fn signal_raw(&self, executor: impl PgExecutor<'_>, queue: &str, name: &str, payload: &RawValue) -> Result<usize, JobsError> {
        let woken = sqlx::query_scalar::<_, i32>(self.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).unwrap_or_default())
    }

    // --- [DELIVERIES]

    pub async fn complete(&self, executor: impl PgExecutor<'_>, id: &str, delivery: &str) -> Result<bool, JobsError> {
        let (id, delivery) = parse_lease(id, delivery)?;
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(id).bind(delivery).fetch_one(executor).await?)
    }

    pub async fn handle(&self, executor: impl PgExecutor<'_>, request: &HandlerRequest) -> Result<HandlerResponse, JobsError> {
        match request {
            HandlerRequest::Step { id, delivery, name, result } => {
                let (id, delivery) = parse_lease(id, delivery)?;
                let step = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.step($1, $2, $3, $4)")).bind(id).bind(delivery).bind(name).bind(result.as_deref().map(Json));
                Ok(HandlerResponse::Step { result: step.fetch_one(executor).await?.map(|Json(value)| value) })
            }
            HandlerRequest::Sleep { id, delivery, duration } => {
                let (id, delivery) = parse_lease(id, delivery)?;
                let sleep = sqlx::query_scalar(self.sql("SELECT jobs.sleep($1, $2, $3)")).bind(id).bind(delivery).bind(duration.get());
                Ok(HandlerResponse::Sleep(sleep.fetch_one(executor).await?))
            }
            HandlerRequest::Wait { id, delivery, name, timeout } => {
                let (id, delivery) = parse_lease(id, delivery)?;
                let wait = sqlx::query_scalar::<_, Option<Json<SignalResult>>>(self.sql("SELECT jobs.wait($1, $2, $3, $4)")).bind(id).bind(delivery).bind(name).bind(timeout.get());
                Ok(HandlerResponse::Wait(wait.fetch_one(executor).await?.map(|Json(result)| result)))
            }
            HandlerRequest::Signal { queue, name, payload } => self.signal_raw(executor, queue, name, payload).await.map(HandlerResponse::Signal),
            HandlerRequest::Key { id, name } => Ok(HandlerResponse::Key(idempotency_key(id, name).to_string())),
        }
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

    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Snapshot, JobsError> {
        #[derive(Deserialize)]
        struct Sample<Row> {
            #[serde(flatten)]
            row: Row,
            age_micros: Option<i128>,
        }

        let sample = sqlx::query_as::<_, (jiff_sqlx::Timestamp, Json<Vec<Sample<Queue>>>, Json<Vec<ConsumerGroup>>, Json<Vec<Sample<Outbox>>>)>(
            self.sql(include_str!("statistics.sql")),
        );
        let (at, Json(queues), Json(consumer_groups), Json(outboxes)) = sample.fetch_one(executor).await?;
        let duration = |micros: Option<i128>| micros.map(SignedDuration::from_micros_i128);
        Ok(Snapshot {
            at: at.to_jiff(),
            queues: queues.into_iter().map(|Sample { row, age_micros }| Queue { oldest_ready: duration(age_micros), ..row }).collect(),
            consumer_groups,
            outboxes: outboxes.into_iter().map(|Sample { row, age_micros }| Outbox { oldest_pending: duration(age_micros), ..row }).collect(),
        })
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
