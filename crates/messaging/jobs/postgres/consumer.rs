use core::{future::pending, num::NonZero, pin::pin, time::Duration};

use futures::future::select;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::value::RawValue;
use sqlx::{FromRow, PgConnection, PgExecutor, Row, ValueRef, postgres::PgRow, types::Json};
use tokio::{
    sync::{OnceCell, watch},
    time::{Instant, sleep},
};
use uuid::Uuid;

use super::statistics::{WorkerDrain, WorkerStatistics};
use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, ask, retry_transient, with_connection};
use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{Envelope, InitialPosition, Lease};
use crate::operation::{Answer, Operation};
use crate::store::{DeliveryChange, LeaseGrant, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest, Store, WorkerActivity, WorkerRecord};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Consumer {
    pub(super) postgres: Postgres,
    pub(super) name: String,
    pub(super) group: Option<(String, InitialPosition)>,
    pub(super) heard: watch::Receiver<bool>,
    pub(super) presence: OnceCell<()>,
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

    async fn record(&self, executor: impl PgExecutor<'_>, step: &StepRequest) -> Result<(Option<Box<RawValue>>, bool, Option<String>), sqlx::Error> {
        let schema = self.postgres.schema();
        let StepRequest { lease, id, operation, parent, result, receipt } = step;
        let kind = match operation {
            Operation::Step { .. } => "step",
            Operation::Effect { .. } => "effect",
            Operation::Sleep { .. } => "sleep",
            Operation::Wait { .. } => "wait",
            Operation::Completion => {
                let completed = "SELECT coalesce(settled = $2 AND outcome = 'done', false) FROM jobs.job WHERE id = $1 FOR SHARE";
                let is_completed = sqlx::query_scalar::<_, bool>(schema.sql(completed)).bind(lease.id).bind(lease.delivery).fetch_one(executor).await?;
                return Ok((is_completed.then(|| RawValue::NULL.to_owned()), false, None));
            }
        };
        let recording =
            sqlx::query_as::<_, (Option<Json<Box<RawValue>>>, Option<bool>, Option<String>)>(schema.sql("SELECT * FROM jobs.record_step($1, $2, $3, $4::jobs.operation_kind, $5, $6, $7, $8, $9)"));
        let recording = recording.bind(lease.id).bind(lease.delivery).bind(id).bind(kind).bind(operation.name()).bind(parent);
        let (recorded, unknown, receipt) = recording.bind(result.as_deref().map(Json)).bind(operation.delay()).bind(receipt.as_deref()).fetch_one(executor).await?;
        Ok((recorded.map(|Json(value)| value), unknown.unwrap_or(false), receipt))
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
                    let leasing = query(
                        "SELECT l.*, CASE WHEN l.id IS NULL THEN jobs.next_visible($1, $6, $4, $8, $9) END AS due
                         FROM (SELECT) asked LEFT JOIN jobs.lease($1, $2, $5, $3, $6, $4, $7, $8, $9) l ON true",
                        request.submit(),
                    );
                    let leasing = leasing.bind(i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX)).bind(config.version.as_deref()).bind(from.map(|from| from.to_string()));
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
        let changes = serde_json::to_string(&changes.iter().map(|(lease, change)| Update { lease, change }).collect::<Vec<_>>())?;
        let updating = async |connection: &mut PgConnection| -> Result<Vec<LeaseStatus>, JobsError> {
            Ok(ask!(self.postgres.schema(), connection, "array(SELECT jobs.update_deliveries($1::json, $2))", &changes, config.lease.get()))
        };
        with_connection(self.postgres.leases(), lease_request_timeout(config), updating).await
    }

    async fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> Result<ScheduleState, JobsError> {
        let enqueuing = async |connection: &mut PgConnection| -> Result<ScheduleState, JobsError> {
            Ok(ask!(self.postgres.schema(), connection, "(SELECT s FROM jobs.enqueue_scheduled($1, $2, $3) s)", &self.name, name, due.map(jiff_sqlx::Timestamp::from)))
        };
        with_connection(self.postgres.leases(), REQUEST_LIMIT, enqueuing).await
    }

    async fn record_step(&self, step: &StepRequest) -> Result<Answer, JobsError> {
        let recording = retry_transient(async || with_connection(self.postgres.leases(), REQUEST_LIMIT, async |connection| self.record(connection, step).await).await);
        let (result, unknown, receipt) = recording.await?;
        step.answer(result, unknown, receipt)
    }

    async fn observe(&self, worker: &WorkerRecord) {
        let mut activity = worker.activity.clone();
        let ended = async { while activity.changed().await.is_ok() {} };
        _ = select(pin!(ended), pin!(self.report(worker))).await;
        let last = worker.activity.borrow().clone();
        drop(self.record_worker(worker, &last, Duration::ZERO, RESPONSE_LIMIT).await);
    }
}

#[derive(Serialize)]
struct Update<'change> {
    #[serde(flatten)]
    lease: &'change Lease,
    #[serde(flatten)]
    change: &'change DeliveryChange,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl FromRow<'_, PgRow> for LeaseGrant {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        let attempt = NonZero::<u32>::try_from(row.try_get::<NonZero<i32>, _>("attempt")?).map_err(|source| sqlx::Error::ColumnDecode { index: "attempt".to_owned(), source: source.into() })?;
        let envelope = Envelope {
            lease: Lease { id: row.try_get("id")?, delivery: row.try_get("delivery")?, attempt },
            enqueued: row.try_get::<jiff_sqlx::Timestamp, _>("enqueued")?.to_jiff(),
            deadline: row.try_get::<Option<jiff_sqlx::Timestamp>, _>("deadline")?.map(jiff_sqlx::Timestamp::to_jiff),
            position: row.try_get("position")?,
            headers: row.try_get::<Json<_>, _>("headers")?.0,
            payload: row.try_get("payload")?,
        };
        Ok(Self { envelope, remaining: row.try_get::<Option<i64>, _>("remaining")?.map(|micros| Duration::from_micros(micros.unsigned_abs())) })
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
