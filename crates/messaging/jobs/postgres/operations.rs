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
use crate::job::{DeadLetter, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, Lease, NewJob, Replay};
use crate::worker::state_machine::Recorded;
use crate::workflow::StepRequest;

// --- [OPERATIONS] ----------------------------------------------------------------------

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

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, name: &str, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, 'step', $3, $4)"));
        Ok(recorded.bind(lease.id).bind(lease.delivery).bind(name).bind(result.map(Json)).fetch_one(executor).await?.map(|Json(value)| value))
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, StepRequest { lease, position, operation, result, delay }: &StepRequest) -> Recorded {
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6, $7)"));
        let recorded = recorded.bind(lease.id).bind(lease.delivery).bind(operation.kind).bind(&operation.name).bind(result.as_deref().map(Json));
        Ok(recorded.bind(*delay).bind(position.map(NonZero::<i64>::from)).fetch_one(executor).await?.map(|Json(value)| value))
    }

    // --- [JOBS]

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<Option<JobStatus>, JobsError> {
        let status = sqlx::query_scalar(self.sql(
            "SELECT CASE WHEN j.finished_at IS NULL THEN json_build_object('pending', json_build_object('leased', j.delivery IS NOT NULL AND j.visible_at > jobs.now()))
                         ELSE json_build_object(CASE j.outcome WHEN 'done' THEN 'completed' WHEN 'cancelled' THEN 'cancelled' ELSE 'failed' END,
                                                json_build_object('at', j.finished_at, 'cause', j.outcome, 'failure', j.failure)) END
             FROM jobs.require_local_queue($1, NULL) q CROSS JOIN LATERAL (SELECT * FROM jobs.job WHERE queue = q.name AND id = $2 LIMIT 1) j",
        ));
        Ok(status.bind(queue).bind(id).fetch_optional(executor).await?.map(|Json(status)| status))
    }

    pub async fn cancel(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid) -> Result<bool, JobsError> {
        let cancel = sqlx::query_scalar(self.sql("SELECT jobs.cancel(name, $2) FROM jobs.require_local_queue($1, NULL)"));
        Ok(cancel.bind(queue).bind(id).fetch_one(executor).await?)
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, name: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id)).unzip();
        let letters = sqlx::query_scalar::<_, Json<DeadLetter>>(self.sql(
            "SELECT json_build_object('id', j.id, 'attempt', j.attempt, 'cause', j.outcome, 'failure', j.failure, 'enqueued', j.enqueued_at, 'finished', j.finished_at, 'headers', j.headers,
                                      'payload', j.message, 'stream', CASE WHEN j.stream_position IS NOT NULL THEN json_build_object('group', j.stream_group, 'position', j.stream_position) END)
             FROM jobs.require_local_queue($1, NULL) q CROSS JOIN LATERAL (
                 SELECT * FROM jobs.job
                 WHERE queue = q.name AND outcome >= 'failed' AND finished_at > statement_timestamp() - q.retention
                   AND (finished_at, id) > (coalesce($4, '-infinity'), $5) AND ($3 IS NULL OR outcome::text = $3)
                 ORDER BY finished_at, id LIMIT $2
             ) j ORDER BY j.finished_at, j.id",
        ));
        let letters = letters.bind(name).bind(NonZero::<i32>::from(limit)).bind(cause.map(|cause| cause.to_string())).bind(after_at).bind(after_id);
        Ok(letters.fetch_all(executor).await?.into_iter().map(|Json(letter)| letter).collect())
    }

    pub async fn replay(&self, executor: impl PgExecutor<'_>, id: Uuid) -> Result<Replay, JobsError> { Ok(sqlx::query_scalar(self.sql("SELECT jobs.replay($1)")).bind(id).fetch_one(executor).await?) }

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

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group(name, $2, jobs.resolve_position(name, $3, $4)) FROM jobs.require_local_queue($1, true)"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn delete_group(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str) -> Result<GroupChange, JobsError> {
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

    pub async fn forget_destination(&self, executor: impl PgExecutor<'_>, queue: &str) -> Result<(), JobsError> {
        Ok(sqlx::query(self.sql("SELECT jobs.forget_destination($1)")).bind(queue).execute(executor).await.map(drop)?)
    }

    pub async fn conflicts(&self, executor: impl PgExecutor<'_>, queue: &str, limit: NonZero<u16>) -> Result<Vec<ConflictingMessage>, JobsError> {
        let conflicts = sqlx::query_as(self.sql(
            "SELECT o.* FROM jobs.find_queue($1) q CROSS JOIN LATERAL (
                 SELECT id, queue, signal, key, sent_at, conflicted_at, refusal, message AS payload
                 FROM jobs.outbox WHERE queue = q.name AND conflicted_at IS NOT NULL ORDER BY conflicted_at, id LIMIT $2
             ) o ORDER BY o.conflicted_at, o.id",
        ));
        Ok(conflicts.bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(executor).await?)
    }

    pub async fn resolve_conflict(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid, resolution: ConflictResolution) -> Result<bool, JobsError> {
        let resolve = "WITH resolved AS (
                           UPDATE jobs.outbox o SET id = n.id, digest = jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers),
                                                    acknowledged_at = CASE WHEN $3 THEN clock_timestamp() END, conflicted_at = NULL, accepted_position = NULL, refusal = NULL
                           FROM (SELECT CASE WHEN $3 THEN $2 ELSE uuidv7() END AS id) n WHERE o.queue = $1 AND o.id = $2 AND o.conflicted_at IS NOT NULL RETURNING jobs.notify_relay(o.queue))
                       SELECT EXISTS (SELECT FROM resolved) FROM jobs.find_queue($1)";
        Ok(sqlx::query_scalar(self.sql(resolve)).bind(queue).bind(id).bind(resolution == ConflictResolution::Discard).fetch_one(executor).await?)
    }
}
