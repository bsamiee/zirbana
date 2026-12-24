use core::num::NonZero;
use core::time::Duration;

use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::postgres::PgBindIterExt;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool};
use tokio::time::sleep;
use uuid::Uuid;

use super::queue::identity;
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
        let (id, delivery) = identity(id, delivery)?;
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(id).bind(delivery).fetch_one(executor).await?)
    }

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, name: &str, result: Option<&RawValue>) -> Recorded {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        self.record_step(executor, &StepRequest { lease: lease.clone(), position: None, operation, result: result.map(ToOwned::to_owned), delay: None }).await
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, StepRequest { lease, position, operation, result, delay }: &StepRequest) -> Recorded {
        let (id, delivery) = identity(&lease.id, &lease.delivery)?;
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6, $7)")).bind(id).bind(delivery);
        let recorded =
            recorded.bind(operation.kind).bind(&operation.name).bind(result.as_deref().map(Json)).bind(delay.map(PositiveDuration::get)).bind(position.map(NonZero::<u32>::get).map(i64::from));
        Ok(recorded.fetch_one(executor).await?.map(|Json(value)| value))
    }

    pub(super) async fn open_operation(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<(), JobsError> {
        let (id, delivery) = identity(&lease.id, &lease.delivery)?;
        let opened = sqlx::query(self.sql("SELECT jobs.set_operation_context(j.id, j.replayed + 1) FROM jobs.job j WHERE j.id = $1 AND j.delivery = $2")).bind(id).bind(delivery);
        opened.fetch_optional(executor).await?.map(drop).ok_or_else(|| JobsError::LeaseLost { id: lease.id.clone(), delivery: lease.delivery.clone() })
    }

    // --- [JOBS]

    pub async fn status(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<Option<JobStatus>, JobsError> {
        let row = sqlx::query_as::<_, (bool, Option<jiff_sqlx::Timestamp>, bool, Option<DeadLetterCause>)>(self.sql(
            "SELECT delivery IS NOT NULL AND visible_at > jobs.now(), finished_at, outcome IS NOT DISTINCT FROM 'cancelled', CASE WHEN outcome >= 'failed' THEN outcome::text END
             FROM jobs.job WHERE queue = $1 AND id = $2",
        ));
        let row = row.bind(queue).bind(id.parse::<Uuid>().ok()).fetch_optional(executor).await?;
        Ok(row.map(|(leased, at, cancelled, cause)| match (at.map(jiff_sqlx::Timestamp::to_jiff), cause) {
            (None, _) => JobStatus::Pending { leased },
            (Some(at), Some(cause)) => JobStatus::Failed { at, cause },
            (Some(at), None) if cancelled => JobStatus::Cancelled { at },
            (Some(at), None) => JobStatus::Completed { at },
        }))
    }

    pub async fn cancel(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<bool, JobsError> {
        let cancel = sqlx::query_scalar(self.sql(
            "WITH ended AS (UPDATE jobs.job j SET outcome = 'cancelled', finished_at = clock_timestamp(), delivery = NULL
                            WHERE j.queue = $1 AND j.id = $2 AND j.finished_at IS NULL RETURNING j.queue, jobs.unblocks(j) AS wakes)
             SELECT count(*) > 0 FROM (SELECT CASE WHEN wakes THEN jobs.notify_workers(queue) END FROM ended) woken",
        ));
        Ok(cancel.bind(queue).bind(id.parse::<Uuid>().ok()).fetch_one(executor).await?)
    }

    pub async fn dead_letters(&self, executor: impl PgExecutor<'_>, name: &str, filter: impl Into<DeadLetterFilter>) -> Result<Vec<DeadLetter>, JobsError> {
        let DeadLetterFilter { limit, cause, after } = filter.into();
        let (after_at, after_id) = after.map(|(at, id)| (jiff_sqlx::Timestamp::from(at), id.parse::<Uuid>().unwrap_or_default())).unzip();
        let letters = sqlx::query_as(self.sql(
            "SELECT j.id::text, j.attempt, j.outcome::text AS cause, j.enqueued_at AS enqueued, j.finished_at AS finished, j.headers::jsonb AS headers, j.message AS payload,
                    CASE WHEN j.stream_position IS NOT NULL THEN json_build_object('group', j.stream_group, 'position', j.stream_position) END AS stream
             FROM jobs.job j JOIN jobs.queue q ON q.name = j.queue
             WHERE q.name = $1 AND q.remote_app IS NULL AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention
               AND ($3::text IS NULL OR j.outcome::text = $3) AND ($4::timestamptz IS NULL OR (j.finished_at, j.id) > ($4, $5))
             ORDER BY j.finished_at, j.id LIMIT $2",
        ));
        Ok(letters.bind(name).bind(NonZero::<i32>::from(limit)).bind(cause).bind(after_at).bind(after_id).fetch_all(executor).await?)
    }

    pub async fn replay(&self, executor: impl PgExecutor<'_>, id: &str) -> Result<Replay, JobsError> {
        let replay = sqlx::query_scalar(self.sql(
            "WITH dead AS (SELECT j.id, EXISTS (SELECT FROM jobs.job k WHERE k.queue = j.queue AND k.key = j.key AND k.finished_at IS NULL) AS is_taken
                           FROM jobs.job j JOIN jobs.queue q ON q.name = j.queue
                           WHERE j.id = $1 AND q.remote_app IS NULL AND j.outcome >= 'failed' AND j.finished_at > clock_timestamp() - q.retention FOR UPDATE OF j),
                  queued AS (UPDATE jobs.job j SET attempt = 0, replayed = 0, visible_at = jobs.now(), finished_at = NULL, outcome = NULL
                             FROM dead d WHERE j.id = d.id AND NOT d.is_taken RETURNING j.queue)
             SELECT CASE WHEN count(*) > 0 THEN 'queued' WHEN EXISTS (SELECT FROM dead) THEN 'key_in_use' ELSE 'unavailable' END FROM (SELECT jobs.notify_workers(queue) FROM queued) woken",
        ));
        Ok(replay.bind(id.parse::<Uuid>().ok()).fetch_one(executor).await?)
    }

    pub async fn discard_dead(&self, executor: impl PgExecutor<'_>, queue: &str, id: &str) -> Result<bool, JobsError> {
        let discard = sqlx::query(self.sql("DELETE FROM jobs.job WHERE queue = $1 AND id = $2 AND outcome >= 'failed'")).bind(queue).bind(id.parse::<Uuid>().ok());
        Ok(discard.execute(executor).await?.rows_affected() != 0)
    }

    // --- [QUEUES]

    pub async fn pause(&self, executor: impl PgExecutor<'_>, queue: &str, paused: bool) -> Result<bool, JobsError> {
        let pause = "WITH changed AS (UPDATE jobs.queue SET paused = $2 WHERE name = $1 AND remote_app IS NULL AND paused IS DISTINCT FROM $2 RETURNING name)
                     SELECT count(*) > 0 FROM (SELECT jobs.notify_workers(name) FROM changed) woken";
        Ok(sqlx::query_scalar(self.sql(pause)).bind(queue).bind(paused).fetch_one(executor).await?)
    }

    pub async fn retire(&self, executor: impl PgExecutor<'_>, name: &str) -> Result<bool, JobsError> {
        let retire = "WITH held AS (SELECT name FROM jobs.queue WHERE name = $1 AND NOT retired FOR UPDATE),
                           changed AS (UPDATE jobs.queue q SET retired = true, paused = false FROM held h WHERE q.name = h.name RETURNING q.name)
                      SELECT count(*) > 0 FROM (SELECT jobs.notify_workers(name) FROM changed) woken";
        Ok(sqlx::query_scalar(self.sql(retire)).bind(name).fetch_one(executor).await?)
    }

    pub async fn route_to_version(&self, executor: impl PgExecutor<'_>, queue: &str, version: &str) -> Result<(), JobsError> {
        let route = "WITH newest AS (INSERT INTO jobs.worker_version (queue, version, first_leased_at)
                         SELECT q.name, $2, greatest(jobs.now(), (SELECT max(c.first_leased_at) + interval '1 microsecond' FROM jobs.worker_version c WHERE c.queue = q.name))
                         FROM jobs.require_local_queue($1, false) q
                         ON CONFLICT (queue, version) DO UPDATE SET first_leased_at = excluded.first_leased_at RETURNING queue)
                     SELECT jobs.notify_workers(queue) FROM newest";
        Ok(sqlx::query(self.sql(route)).bind(queue).bind(version).execute(executor).await.map(drop)?)
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<bool, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn delete_group(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.move_group($1, $2, NULL)")).bind(stream).bind(group).fetch_one(executor).await?)
    }

    // --- [MAINTENANCE]

    pub async fn maintain(&self, executor: impl PgExecutor<'_>) -> Result<Duration, JobsError> {
        let seconds = sqlx::query_scalar::<_, f64>(self.sql("SELECT extract(epoch FROM jobs.maintain())::float8")).fetch_one(executor).await?;
        Ok(Duration::try_from_secs_f64(seconds).unwrap_or(REQUEST_LIMIT))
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
            "SELECT id, queue, signal, key, sent_at, conflicted_at, message AS payload FROM jobs.outbox
             WHERE queue = $1 AND conflicted_at IS NOT NULL ORDER BY conflicted_at, id LIMIT $2",
        ));
        Ok(conflicts.bind(queue).bind(NonZero::<i32>::from(limit)).fetch_all(executor).await?)
    }

    pub async fn resolve_conflict(&self, executor: impl PgExecutor<'_>, queue: &str, id: Uuid, resolution: ConflictResolution) -> Result<bool, JobsError> {
        let resolve = self.sql(match resolution {
            ConflictResolution::Requeue =>
                "WITH requeued AS (UPDATE jobs.outbox o SET id = n.id, digest = jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers),
                                          conflicted_at = NULL, accepted_position = NULL
                                   FROM (SELECT uuidv7() AS id) n WHERE o.queue = $1 AND o.id = $2 AND o.conflicted_at IS NOT NULL RETURNING o.queue)
                 SELECT jobs.notify_relay(queue) FROM requeued",
            ConflictResolution::Discard =>
                "UPDATE jobs.outbox SET acknowledged_at = clock_timestamp(), conflicted_at = NULL, accepted_position = NULL WHERE queue = $1 AND id = $2 AND conflicted_at IS NOT NULL",
        });
        Ok(sqlx::query(resolve).bind(queue).bind(id).execute(executor).await?.rows_affected() != 0)
    }
}
