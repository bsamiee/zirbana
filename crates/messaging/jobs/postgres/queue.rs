use core::{num::NonZero, time::Duration};
use std::borrow::Cow;

use futures::future::OptionFuture;
use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::{
    FromRow, PgExecutor, Row, ValueRef,
    postgres::PgBindIterExt,
    types::{Json, Text},
};
use tokio::{
    sync::watch,
    time::{Instant, sleep},
};
use uuid::Uuid;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, retry_transient, schema::Schema, with_connection};
use crate::errors::JobsError;
use crate::job::{Envelope, GroupChange, InitialPosition, Lease, NewJob};
use crate::worker::Draining;
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Recorded, ScheduleState, truncate_interval};
use crate::workflow::{Answer, Operation, OperationKind, StepRequest};
use crate::{schedule::PositiveDuration, worker::WorkerConfig, worker::driver::Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Consumer {
    pub(super) postgres: Postgres,
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
    pub(super) heard: watch::Receiver<bool>,
}

impl Store for Consumer {
    async fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> Result<Leased, JobsError> {
        let (lease, version) = (config.lease.get(), config.version.as_deref());
        let (group, from) = self.group.as_ref().map_or(("", None), |(group, from)| (group.as_str(), Some(*from)));
        let asking = with_connection(self.postgres.leases(), lease_request_timeout(config), async |connection| {
            let query = |text, deliveries| sqlx::query(self.postgres.schema().sql(text)).bind(&self.name).bind(deliveries).bind(lease).bind(group);
            let leasing = match request.submitted() {
                Some(deliveries) => query("SELECT l.*, CASE WHEN l.id IS NULL THEN 0::bigint END AS due FROM (SELECT) asked LEFT JOIN jobs.recover_lease($1, $2, $3, $4) l ON true", deliveries),
                None => {
                    let attempts = i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX);
                    let (from_start, position) = from.map(InitialPosition::parameters).unzip();
                    let leasing = query(
                        "SELECT l.*, CASE WHEN l.id IS NULL THEN jobs.next_visible($1, $6, $4) END AS due FROM (SELECT) asked LEFT JOIN jobs.lease($1, $2, $5, $3, $6, $4, $7, $8) l ON true",
                        request.submit(),
                    );
                    leasing.bind(attempts).bind(version).bind(from_start).bind(position.flatten())
                }
            };
            Ok::<_, sqlx::Error>((Instant::now() + lease, leasing.fetch_all(connection).await?))
        });
        let (deadline, rows) = asking.await?;
        let (envelopes, due) = match rows.as_slice() {
            [row] if row.try_get_raw("id")?.is_null() => (Vec::new(), row.try_get::<Option<i64>, _>("due")?),
            rows => (rows.iter().map(Envelope::from_row).collect::<Result<_, _>>()?, None),
        };
        let due = due.map(|due| match due {
            ..0 => Duration::from_micros(due.unsigned_abs()).min(config.poll_interval.get()),
            0.. => Duration::from_micros(due.unsigned_abs()),
        });
        let polled = (!*self.heard.borrow()).then_some(config.poll_interval.get());
        let present = version.map(|_| lease / 2);
        Ok(Leased { envelopes, deadline, next_poll: [due, polled, present].into_iter().flatten().min().map(|wait| Instant::now() + wait) })
    }

    async fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> Result<Vec<LeaseStatus>, JobsError> {
        let delay = |change: &DeliveryChange| match change {
            DeliveryChange::Renew => Some(config.lease.get()),
            DeliveryChange::Retry { delay, .. } => Some(*delay),
            DeliveryChange::Dead { .. } | DeliveryChange::Done | DeliveryChange::Release => None,
        };
        let reasons = changes.iter().map(|(_, change)| match change {
            DeliveryChange::Retry { reason, .. } | DeliveryChange::Dead { reason, .. } => reason.as_deref().map(|text| match text {
                text if text.contains('\0') => Cow::Owned(text.replace('\0', "\u{FFFD}")),
                text => Cow::Borrowed(text),
            }),
            DeliveryChange::Renew | DeliveryChange::Done | DeliveryChange::Release => None,
        });
        let updating = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.update_deliveries($1, $2, $3, $4, $5)::text"))
            .bind(changes.iter().map(|(lease, _)| lease.id).bind_iter())
            .bind(changes.iter().map(|(lease, _)| lease.delivery).bind_iter())
            .bind(changes.iter().map(|(_, change)| Text(change)).bind_iter())
            .bind(changes.iter().map(|(_, change)| delay(change)).bind_iter())
            .bind(reasons.bind_iter());
        with_connection(self.postgres.leases(), lease_request_timeout(config), async |connection| updating.fetch_all(connection).await).await
    }

    async fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> Result<ScheduleState, JobsError> {
        let enqueuing =
            sqlx::query_as::<_, (Option<jiff_sqlx::Timestamp>, jiff_sqlx::Timestamp)>(self.postgres.schema().sql("SELECT last_scheduled_at, clock FROM jobs.enqueue_scheduled($1, $2, $3)"));
        let enqueuing = enqueuing.bind(&self.name).bind(name).bind(due.map(jiff_sqlx::Timestamp::from));
        let (last, clock) = with_connection(self.postgres.leases(), REQUEST_LIMIT, async |connection| enqueuing.fetch_one(connection).await).await?;
        Ok(ScheduleState { last: last.map(jiff_sqlx::Timestamp::to_jiff), clock: clock.to_jiff() })
    }

    async fn record_step(&self, step: &StepRequest) -> Recorded {
        retry_transient(async || with_connection(self.postgres.leases(), REQUEST_LIMIT, async |connection| self.postgres.schema().record_step(connection, step).await).await).await
    }

    async fn observe_draining(&self, worker: Uuid, mut states: watch::Receiver<Option<Draining>>, config: &WorkerConfig) {
        let (schema, pool) = (self.postgres.schema(), self.postgres.pool());
        let limit = |until: Instant| RESPONSE_LIMIT.min(until.saturating_duration_since(Instant::now()));
        let (mut retry, mut reported) = (false, None);
        while tokio::select! {
            biased;
            changed = states.changed() => changed.is_ok(),
            () = sleep(RESPONSE_LIMIT), if retry => true,
        } {
            let Some(held) = states.borrow_and_update().clone() else { break };
            reported = Some(held.shutdown_until);
            retry = with_connection(pool, limit(held.shutdown_until), async |connection| {
                let now = Instant::now();
                let remaining = |until: Instant| truncate_interval(until.saturating_duration_since(now));
                sqlx::query(schema.sql(
                    "INSERT INTO jobs.draining_worker (id, queue, stream_group, version, handling, settling, leasing, cancellations, handling_until, shutdown_until, process)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, jobs.now() + $9, jobs.now() + $10, $11)
                     ON CONFLICT (id) DO UPDATE SET handling = excluded.handling, settling = excluded.settling,
                        leasing = excluded.leasing, cancellations = excluded.cancellations, handling_until = excluded.handling_until, shutdown_until = excluded.shutdown_until",
                ))
                .bind(worker)
                .bind(&self.name)
                .bind(self.group.as_ref().map(|(name, _)| name))
                .bind(&config.version)
                .bind(&held.handling)
                .bind(&held.settling)
                .bind(held.leasing)
                .bind(i64::try_from(held.cancellations).unwrap_or(i64::MAX))
                .bind(remaining(held.handling_until))
                .bind(remaining(held.shutdown_until))
                .bind(i64::from(std::process::id()))
                .execute(connection)
                .await
            })
            .await
            .is_err();
        }
        drop(
            OptionFuture::from(
                reported.map(|until| {
                    with_connection(pool, limit(until), async |connection| sqlx::query(schema.sql("DELETE FROM jobs.draining_worker WHERE id = $1")).bind(worker).execute(connection).await)
                }),
            )
            .await,
        );
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lease_request_timeout(config: &WorkerConfig) -> Duration { (config.lease.get() / 4).clamp(RESPONSE_LIMIT, REQUEST_LIMIT) }

impl InitialPosition {
    pub(super) fn parameters(self) -> (bool, Option<i64>) {
        match self {
            Self::Start => (true, None),
            Self::End => (false, None),
            Self::At(position) => (false, Some(i64::try_from(position).unwrap_or(i64::MAX))),
        }
    }
}

impl Schema {
    pub async fn send(&self, executor: impl PgExecutor<'_>, queue: &str, job: &NewJob) -> Result<Uuid, JobsError> {
        let NewJob { payload, key, key_retention, delay, headers } = job;
        let send = sqlx::query_scalar(self.sql("SELECT jobs.send($1, $2::json, $3, $4, $5, $6)")).bind(queue).bind(payload.get());
        Ok(send.bind(key.as_deref()).bind(delay.map(PositiveDuration::get)).bind(Json(headers)).bind(key_retention.map(PositiveDuration::get)).fetch_one(executor).await?)
    }

    pub async fn send_batch<'row>(&self, executor: impl PgExecutor<'_>, jobs: impl Iterator<Item = (&'row str, &'row NewJob)> + Clone + 'row) -> Result<Vec<Uuid>, JobsError> {
        let send = sqlx::query_scalar(self.sql("SELECT * FROM jobs.send_batch($1, $2, $3, $4, $5, $6)"))
            .bind(jobs.clone().map(|(name, _)| name).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.payload.get()).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.key.as_deref()).bind_iter())
            .bind(jobs.clone().map(|(_, job)| job.delay.map(PositiveDuration::get)).bind_iter())
            .bind(jobs.clone().map(|(_, job)| Json(&job.headers)).bind_iter())
            .bind(jobs.map(|(_, job)| job.key_retention.map(PositiveDuration::get)).bind_iter());
        Ok(send.fetch_all(executor).await?)
    }

    pub async fn signal(&self, executor: impl PgExecutor<'_>, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = sqlx::query_scalar::<_, i32>(self.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).unwrap_or_default())
    }

    pub async fn complete(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?)
    }

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, (name, number): (&str, NonZero<u32>), result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        let id = StepRequest::identify(lease, None, &operation, number);
        let step = StepRequest { lease: *lease, id, operation, parent: None, result: result.map(ToOwned::to_owned), delay: None, external: false, receipt: None };
        self.record_step(executor, &step).await.map(Answer::recorded)
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, step: &StepRequest) -> Recorded {
        let StepRequest { lease, id, operation, parent, result, delay, external, receipt } = step;
        let recording =
            sqlx::query_as::<_, (Option<Json<Box<RawValue>>>, Option<bool>, Option<String>)>(self.sql("SELECT * FROM jobs.record_step($1, $2, $3, $4::jobs.operation_kind, $5, $6, $7, $8, $9, $10)"));
        let (recorded, unknown, receipt) = recording
            .bind(lease.id)
            .bind(lease.delivery)
            .bind(id)
            .bind(operation.kind)
            .bind(&operation.name)
            .bind(parent)
            .bind(result.as_deref().map(Json))
            .bind(*delay)
            .bind(*external)
            .bind(receipt.as_deref())
            .fetch_one(executor)
            .await?;
        Ok(step.answer(recorded.map(|Json(value)| value), unknown.unwrap_or(false), receipt))
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }
}
