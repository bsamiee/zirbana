use core::iter;
use core::num::NonZero;
use core::time::Duration;

use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio::time::sleep;
use uuid::Uuid;

use super::relay::{ConflictResolution, ConflictingMessage};
use super::schema::Schema;
use super::{REQUEST_LIMIT, ask};
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{DeadLetter, DeadLetterCause, DeadLetterFilter, InitialPosition, JobStatus, Lease, NewJob, Replay};
use crate::worker::state_machine::Recorded;
use crate::workflow::{Operation, OperationKind, StepRequest};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn send(&self, executor: impl PgExecutor<'_>, queue: &str, job: &NewJob) -> Result<Uuid, JobsError> {
        self.send_batch(executor, iter::once((queue, job))).await?.pop().ok_or(JobsError::UnexpectedReply)
    }

    pub async fn send_batch<'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<Uuid>, JobsError> {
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

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, name: &str, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        self.record_step(executor, &StepRequest { lease: *lease, position: None, operation, result: result.map(ToOwned::to_owned), delay: None }).await
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, StepRequest { lease, position, operation, result, delay }: &StepRequest) -> Recorded {
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6, $7)"));
        let recorded = recorded.bind(lease.id).bind(lease.delivery);
        let recorded =
            recorded.bind(operation.kind).bind(&operation.name).bind(result.as_deref().map(Json)).bind(delay.map(PositiveDuration::get)).bind(position.map(NonZero::<u32>::get).map(i64::from));
        Ok(recorded.fetch_one(executor).await?.map(|Json(value)| value))
    }

    // --- [JOBS]

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<Option<JobStatus>, JobsError> {
        let row = sqlx::query_as::<_, (bool, Option<jiff_sqlx::Timestamp>, bool, Option<DeadLetterCause>, Option<String>)>(self.sql(
            "SELECT j.delivery IS NOT NULL AND j.visible_at > jobs.now(), j.finished_at, j.outcome IS NOT DISTINCT FROM 'cancelled', CASE WHEN j.outcome >= 'failed' THEN j.outcome::text END, j.failure
             FROM jobs.require_local_queue($1, NULL) q CROSS JOIN LATERAL (SELECT * FROM jobs.job WHERE queue = q.name AND id = $2 LIMIT 1) j",
        ));
        let row = row.bind(queue).bind(id).fetch_optional(executor).await?;
        Ok(row.map(|(leased, at, cancelled, cause, failure)| match (at.map(jiff_sqlx::Timestamp::to_jiff), cause) {
            (None, _) => JobStatus::Pending { leased },
            (Some(at), Some(cause)) => JobStatus::Failed { at, cause, failure },
            (Some(at), None) if cancelled => JobStatus::Cancelled { at },
            (Some(at), None) => JobStatus::Completed { at },
        }))
    }

    pub async fn cancel(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<bool, JobsError> {
        let cancel = sqlx::query_scalar(self.sql("SELECT jobs.cancel(name, $2) FROM jobs.require_local_queue($1, NULL)"));
        Ok(cancel.bind(queue).bind(id).fetch_one(executor).await?)
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, name: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id)).unzip();
        let letters = sqlx::query_as(self.sql(
            "SELECT letter.* FROM jobs.require_local_queue($1, NULL) q CROSS JOIN LATERAL (
                 SELECT j.id, j.attempt, j.outcome::text AS cause, j.failure, j.enqueued_at AS enqueued, j.finished_at AS finished, j.headers::jsonb AS headers, j.message AS payload,
                        CASE WHEN j.stream_position IS NOT NULL THEN json_build_object('group', j.stream_group, 'position', j.stream_position) END AS stream
                 FROM jobs.job j
                 WHERE j.queue = q.name AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention
                   AND (j.finished_at, j.id) > (coalesce($4, '-infinity'), $5) AND ($3::text IS NULL OR j.outcome::text = $3)
                 ORDER BY j.finished_at, j.id LIMIT $2
             ) letter ORDER BY letter.finished, letter.id",
        ));
        Ok(letters.bind(name).bind(NonZero::<i32>::from(limit)).bind(cause).bind(after_at).bind(after_id).fetch_all(executor).await?)
    }

    pub async fn replay(&self, executor: impl PgExecutor<'_>, id: Uuid) -> Result<Replay, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.replay($1)")).bind(id).fetch_one(executor).await?)
    }

    pub async fn discard_dead(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<bool, JobsError> {
        let discard = "WITH discarded AS (DELETE FROM jobs.job WHERE queue = $1 AND id = $2 AND outcome >= 'failed' RETURNING id)
                       SELECT EXISTS (SELECT FROM discarded) FROM jobs.require_local_queue($1, NULL)";
        Ok(sqlx::query_scalar(self.sql(discard)).bind(queue).bind(id).fetch_one(executor).await?)
    }

    // --- [QUEUES]

    pub async fn pause(&self, executor: impl PgExecutor<'_>, queue: &str, paused: bool) -> Result<bool, JobsError> {
        let pause = "WITH changed AS (UPDATE jobs.queue SET paused = $2 WHERE name = $1 AND paused <> $2 RETURNING jobs.notify_workers(name))
                     SELECT EXISTS (SELECT FROM changed) FROM jobs.require_local_queue($1, NULL)";
        Ok(sqlx::query_scalar(self.sql(pause)).bind(queue).bind(paused).fetch_one(executor).await?)
    }

    pub async fn retire(&self, executor: impl PgExecutor<'_>, name: &str) -> Result<bool, JobsError> {
        let retire = "WITH held AS (SELECT name FROM jobs.queue WHERE name = $1 AND NOT retired FOR UPDATE),
                           changed AS (UPDATE jobs.queue q SET retired = true, paused = false FROM held h WHERE q.name = h.name RETURNING jobs.notify_workers(q.name))
                      SELECT EXISTS (SELECT FROM changed) FROM jobs.find_queue($1)";
        Ok(sqlx::query_scalar(self.sql(retire)).bind(name).fetch_one(executor).await?)
    }

    pub async fn route_to_version(&self, executor: impl PgExecutor<'_>, queue: &str, version: &str) -> Result<(), JobsError> {
        let route = "WITH routed AS (UPDATE jobs.job SET run_version = $2 WHERE queue = $1 AND finished_at IS NULL AND run_version <> $2)
                     SELECT jobs.notify_workers(name) FROM jobs.require_local_queue($1, NULL)";
        Ok(sqlx::query(self.sql(route)).bind(queue).bind(version).execute(executor).await.map(drop)?)
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<bool, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group(name, $2, jobs.resolve_position(name, $3, $4)) FROM jobs.require_local_queue($1, true)"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn delete_group(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.move_group(name, $2, NULL) FROM jobs.require_local_queue($1, true)")).bind(stream).bind(group).fetch_one(executor).await?)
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

    // --- [CONFLICTS]

    pub async fn conflicts(&self, executor: impl PgExecutor<'_>, queue: &str, limit: NonZero<u16>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let conflicts = sqlx::query_as(self.sql(
            "SELECT o.* FROM jobs.find_queue($1) q CROSS JOIN LATERAL (
                 SELECT id, queue, signal, key, sent_at, conflicted_at, message AS payload FROM jobs.outbox WHERE queue = q.name AND conflicted_at IS NOT NULL ORDER BY conflicted_at, id LIMIT $2
             ) o ORDER BY o.conflicted_at, o.id",
        ));
        Ok(conflicts.bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(executor).await?)
    }

    pub async fn resolve_conflict(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid, resolution: ConflictResolution) -> Result<bool, JobsError> {
        let resolve = self.sql(match resolution {
            ConflictResolution::Requeue =>
                "WITH resolved AS (UPDATE jobs.outbox o SET id = n.id, digest = jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers),
                                          conflicted_at = NULL, accepted_position = NULL
                                   FROM (SELECT uuidv7() AS id) n WHERE o.queue = $1 AND o.id = $2 AND o.conflicted_at IS NOT NULL RETURNING jobs.notify_relay(o.queue))
                 SELECT EXISTS (SELECT FROM resolved) FROM jobs.find_queue($1)",
            ConflictResolution::Discard =>
                "WITH resolved AS (UPDATE jobs.outbox SET acknowledged_at = clock_timestamp(), conflicted_at = NULL, accepted_position = NULL
                                   WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL RETURNING id)
                 SELECT EXISTS (SELECT FROM resolved) FROM jobs.find_queue($1)",
        });
        Ok(sqlx::query_scalar(resolve).bind(queue).bind(id).fetch_one(executor).await?)
    }
}
