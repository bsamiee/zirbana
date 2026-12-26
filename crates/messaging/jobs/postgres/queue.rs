use core::{num::NonZero, time::Duration};

use jiff::Timestamp;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::{FromRow, PgExecutor, Row, ValueRef, postgres::PgBindIterExt, types::Json};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, retry_transient, schema::Schema, with_connection};
use crate::errors::JobsError;
use crate::job::{Envelope, GroupChange, InitialPosition, Lease, NewJob};
use crate::worker::state_machine::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, Recorded, ScheduleState};
use crate::workflow::{Operation, OperationKind, StepRequest};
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
    async fn lease(&self, LeaseRequest { deliveries, is_repeated }: &LeaseRequest, config: &WorkerConfig) -> Result<Leased, JobsError> {
        let (lease, version) = (config.lease.get(), config.version.as_deref());
        let (group, from) = self.group.as_ref().map_or(("", None), |(group, from)| (group.as_str(), Some(*from)));
        let query = |text| sqlx::query(self.postgres.schema().sql(text)).bind(&self.name).bind(deliveries).bind(lease).bind(group);
        let leasing = if *is_repeated {
            query("SELECT l.*, CASE WHEN l.id IS NULL THEN 0::bigint END AS due FROM (SELECT) asked LEFT JOIN jobs.recover_lease($1, $2, $3, $4) l ON true")
        } else {
            let attempts = i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX);
            let (from_start, position) = from.map(InitialPosition::parameters).unzip();
            let leasing = query("SELECT l.*, CASE WHEN l.id IS NULL THEN jobs.next_visible($1, $6, $4) END AS due FROM (SELECT) asked LEFT JOIN jobs.lease($1, $2, $5, $3, $6, $4, $7, $8) l ON true");
            leasing.bind(attempts).bind(version).bind(from_start).bind(position.flatten())
        };
        let asking = with_connection(self.postgres.leases(), lease_request_timeout(config), async |connection| Ok::<_, sqlx::Error>((Instant::now() + lease, leasing.fetch_all(connection).await?)));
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
        let reason = |change: &DeliveryChange| match change {
            DeliveryChange::Retry { reason, .. } | DeliveryChange::Dead { reason, .. } => reason.as_ref().map(|reason| reason.replace('\0', "\u{FFFD}")),
            DeliveryChange::Renew | DeliveryChange::Done | DeliveryChange::Release => None,
        };
        let updating = sqlx::query_scalar::<_, LeaseStatus>(self.postgres.schema().sql("SELECT jobs.update_deliveries($1, $2, $3, $4, $5)::text"))
            .bind(changes.iter().map(|(lease, _)| lease.id).bind_iter())
            .bind(changes.iter().map(|(lease, _)| lease.delivery).bind_iter())
            .bind(changes.iter().map(|(_, change)| change.to_string()).bind_iter())
            .bind(changes.iter().map(|(_, change)| delay(change)).bind_iter())
            .bind(changes.iter().map(|(_, change)| reason(change)).bind_iter());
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

    pub async fn complete(&self, executor: impl PgExecutor<'_>, lease: &Lease) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.complete($1, $2)")).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?)
    }

    pub async fn step(&self, executor: impl PgExecutor<'_>, lease: &Lease, (name, number): (&str, NonZero<u32>), result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        self.record_step(executor, &StepRequest { lease: *lease, operation, number, within: None, result: result.map(ToOwned::to_owned), delay: None }).await
    }

    pub(super) async fn record_step(&self, executor: impl PgExecutor<'_>, StepRequest { lease, operation, number, within, result, delay }: &StepRequest) -> Recorded {
        let recorded = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.record_step($1, $2, $3::jobs.operation_kind, $4, $5, $6, $7, $8)"));
        let recorded = recorded.bind(lease.id).bind(lease.delivery).bind(operation.kind).bind(&operation.name).bind(NonZero::<i64>::from(*number)).bind(within);
        Ok(recorded.bind(result.as_deref().map(Json)).bind(*delay).fetch_one(executor).await?.map(|Json(value)| value))
    }

    pub async fn seek(&self, executor: impl PgExecutor<'_>, stream: &str, group: &str, target: InitialPosition) -> Result<GroupChange, JobsError> {
        let (from_start, position) = target.parameters();
        let seek = sqlx::query_scalar(self.sql("SELECT jobs.move_group($1, $2, jobs.resolve_position($1, $3, $4))"));
        Ok(seek.bind(stream).bind(group).bind(from_start).bind(position).fetch_one(executor).await?)
    }
}
