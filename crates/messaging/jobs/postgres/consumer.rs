use core::{future::pending, pin::pin, time::Duration};
use std::borrow::Cow;

use futures::future::select;
use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;
use sqlx::{
    FromRow, PgExecutor, Row, ValueRef,
    postgres::{PgBindIterExt, PgRow},
    types::{Json, Text},
};
use tokio::{
    sync::{OnceCell, watch},
    time::{Instant, sleep},
};
use uuid::Uuid;

use super::statistics::{WorkerDrain, WorkerStatistics};
use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, retry_transient, with_connection};
use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{Envelope, InitialPosition, Lease};
use crate::operation::Operation;
use crate::store::{DeliveryChange, LeaseGrant, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRecord, StepRequest, Store, WorkerActivity, WorkerRecord};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
enum StepKind {
    Step,
    Effect,
    Sleep,
    Wait,
}

#[derive(Debug)]
pub(super) struct Consumer {
    pub(super) postgres: Postgres,
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
    pub(super) heard: watch::Receiver<bool>,
    pub(super) presence: OnceCell<()>,
}

impl Store for Consumer {
    async fn lease(&self, request: &LeaseRequest, worker: &WorkerRecord) -> Result<Leased, JobsError> {
        let WorkerRecord { config, activity, .. } = worker;
        let recording = async || {
            let current = activity.borrow().clone();
            self.record_worker(worker, &current, config.lease.get(), lease_request_timeout(config)).await
        };
        self.presence.get_or_try_init(recording).await?;
        let (group, from) = self.group.as_ref().map_or(("", None), |(group, from)| (group.as_str(), Some(*from)));
        let asking = with_connection(self.postgres.leases(), lease_request_timeout(config), async |connection| {
            let query = |text, deliveries| sqlx::query(self.postgres.schema().sql(text)).bind(&self.name).bind(deliveries).bind(config.lease.get()).bind(group);
            let leasing = match request.submitted() {
                Some(deliveries) => query("SELECT l.*, CASE WHEN l.id IS NULL THEN 0::bigint END AS due FROM (SELECT) asked LEFT JOIN jobs.recover_lease($1, $2, $3, $4) l ON true", deliveries),
                None => {
                    let (from_start, position) = from.map(InitialPosition::parameters).unzip();
                    let leasing = query(
                        "SELECT l.*, CASE WHEN l.id IS NULL THEN jobs.next_visible($1, $6, $4, $9, $10) END AS due
                         FROM (SELECT) asked LEFT JOIN jobs.lease($1, $2, $5, $3, $6, $4, $7, $8, $9, $10) l ON true",
                        request.submit(),
                    );
                    let leasing = leasing.bind(i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX)).bind(config.version.as_deref()).bind(from_start).bind(position.flatten());
                    leasing.bind(config.origin.as_ref().map(|origin| origin.process.as_str())).bind(config.origin.as_ref().map(|origin| origin.release.as_str()))
                }
            };
            leasing.fetch_all(connection).await
        });
        let rows = asking.await?;
        let (grants, due) = match rows.as_slice() {
            [row] if row.try_get_raw("id")?.is_null() => (Vec::new(), row.try_get::<Option<i64>, _>("due")?),
            rows => (rows.iter().map(LeaseGrant::from_row).collect::<Result<_, _>>()?, None),
        };
        let due = due.map(|due| match due {
            ..0 => Duration::from_micros(due.unsigned_abs()).min(config.poll_interval.get()),
            0.. => Duration::from_micros(due.unsigned_abs()),
        });
        let polled = (!*self.heard.borrow()).then_some(config.poll_interval.get());
        Ok(Leased { grants, next_visible: due.into_iter().chain(polled).min().map(|wait| Instant::now() + wait) })
    }

    async fn update(&self, changes: &[(Lease, DeliveryChange)], WorkerRecord { config, .. }: &WorkerRecord) -> Result<Vec<LeaseStatus>, JobsError> {
        let delay = |change: &DeliveryChange| match change {
            DeliveryChange::Renew => Some(config.lease.get()),
            DeliveryChange::Retry { delay, .. } => Some(*delay),
            DeliveryChange::Dead { .. } | DeliveryChange::Done | DeliveryChange::Release | DeliveryChange::Expire => None,
        };
        let reasons = changes.iter().map(|(_, change)| match change {
            DeliveryChange::Retry { reason, .. } | DeliveryChange::Dead { reason, .. } => reason.as_deref().map(|text| match text {
                text if text.contains('\0') => Cow::Owned(text.replace('\0', "\u{FFFD}")),
                text => Cow::Borrowed(text),
            }),
            DeliveryChange::Renew | DeliveryChange::Done | DeliveryChange::Release | DeliveryChange::Expire => None,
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

    async fn record_step(&self, step: &StepRequest) -> Result<StepRecord, JobsError> {
        retry_transient(async || with_connection(self.postgres.leases(), REQUEST_LIMIT, async |connection| self.record(connection, step).await).await).await
    }

    fn postgres(&self) -> Option<&Postgres> { Some(&self.postgres) }

    async fn observe(&self, worker: &WorkerRecord) {
        let mut activity = worker.activity.clone();
        let ended = async { while activity.changed().await.is_ok() {} };
        _ = select(pin!(ended), pin!(self.report(worker))).await;
        let last = worker.activity.borrow().clone();
        drop(self.record_worker(worker, &last, Duration::ZERO, RESPONSE_LIMIT).await);
    }
}

impl Consumer {
    async fn report(&self, worker: &WorkerRecord) -> ! {
        let (lease, mut activity) = (worker.config.lease.get(), worker.activity.clone());
        loop {
            let current = activity.borrow_and_update().clone();
            let recorded = self.record_worker(worker, &current, lease, lease_request_timeout(&worker.config)).await;
            tokio::select! {
                () = drain_progress(&mut activity) => {}
                () = sleep(recorded.map_or(RESPONSE_LIMIT, |()| lease / 2)) => {}
            }
        }
    }

    async fn record(&self, executor: impl PgExecutor<'_>, step: &StepRequest) -> Result<StepRecord, JobsError> {
        let schema = self.postgres.schema();
        let StepRequest { lease, id, operation, parent, result, receipt } = step;
        let kind = match operation {
            Operation::Step { .. } => StepKind::Step,
            Operation::Effect { .. } => StepKind::Effect,
            Operation::Sleep { .. } => StepKind::Sleep,
            Operation::Wait { .. } => StepKind::Wait,
            Operation::Completion => {
                let completed = "SELECT coalesce(settled = $2 AND outcome = 'done', false) FROM jobs.job WHERE id = $1 FOR SHARE";
                let is_completed = sqlx::query_scalar::<_, bool>(schema.sql(completed)).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?;
                return Ok(step.record(is_completed.then(|| RawValue::NULL.to_owned()), false, None));
            }
        };
        let recording =
            sqlx::query_as::<_, (Option<Json<Box<RawValue>>>, Option<bool>, Option<String>)>(schema.sql("SELECT * FROM jobs.record_step($1, $2, $3, $4::jobs.operation_kind, $5, $6, $7, $8, $9)"));
        let recording = recording.bind(lease.id).bind(lease.delivery).bind(id).bind(kind).bind(operation.name()).bind(parent);
        let (recorded, unknown, receipt) = recording.bind(result.as_deref().map(Json)).bind(operation.delay()).bind(receipt.as_deref()).fetch_one(executor).await?;
        Ok(step.record(recorded.map(|Json(value)| value), unknown.unwrap_or(false), receipt))
    }

    async fn record_worker(&self, WorkerRecord { id, config, .. }: &WorkerRecord, activity: &WorkerActivity, lease: Duration, within: Duration) -> Result<(), JobsError> {
        let now = Instant::now();
        let remaining = |until: Instant| SignedDuration::try_from(until.saturating_duration_since(now)).unwrap_or(SignedDuration::MAX);
        let worker = WorkerStatistics {
            id: *id,
            queue: self.name.clone(),
            group: self.group.as_ref().map(|(name, _)| name.clone()),
            origin: config.origin.clone(),
            replica: config.replica.clone(),
            version: config.version.clone(),
            slots: activity.slots,
            settled: activity.settled,
            handled: SignedDuration::try_from(activity.handling_time(now)).unwrap_or(SignedDuration::MAX),
            handling: activity.handling.keys().copied().collect::<Vec<Uuid>>(),
            settling: activity.settling.iter().copied().collect(),
            is_leasing: activity.is_leasing,
            is_leaving: activity.draining.is_some(),
            drain: activity.draining.map(|draining| WorkerDrain { handling_remaining: remaining(draining.handling_until), remaining: remaining(draining.until) }),
        };
        let recording = sqlx::query(self.postgres.schema().sql("SELECT jobs.record_worker($1, $2)")).bind(Json(worker)).bind(lease);
        with_connection(self.postgres.leases(), within, async |connection| recording.execute(connection).await).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl FromRow<'_, PgRow> for LeaseGrant {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        let deadline = row.try_get::<Option<jiff_sqlx::Timestamp>, _>("deadline")?.map(jiff_sqlx::Timestamp::to_jiff);
        let remaining = row.try_get::<Option<i64>, _>("remaining")?.map(|micros| Duration::from_micros(micros.unsigned_abs()));
        Ok(Self { envelope: Envelope { deadline, ..Envelope::from_row(row)? }, remaining })
    }
}

fn lease_request_timeout(config: &WorkerConfig) -> Duration { (config.lease.get() / 4).clamp(RESPONSE_LIMIT, REQUEST_LIMIT) }

async fn drain_progress(activity: &mut watch::Receiver<WorkerActivity>) {
    while activity.changed().await.is_ok() {
        if activity.borrow().draining.is_some() {
            return;
        }
    }
    pending().await
}
