use core::{future::pending, pin::pin, time::Duration};

use futures::future::select;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgExecutor, types::Json};
use tokio::{
    sync::{OnceCell, watch},
    time::{Instant, sleep},
};

use super::statistics::{WorkerDrain, WorkerStatistics};
use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, ask, retry_transient, with_connection};
use crate::configuration::{WorkerConfig, WorkerOrigin};
use crate::errors::JobsError;
use crate::job::{CancellationReason, InitialPosition, Lease};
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
            activity.mark_unchanged();
            let recorded = self.record_worker(worker, lease, lease_request_timeout(&worker.config)).await;
            tokio::select! {
                () = drain_progress(&mut activity) => {}
                () = sleep(recorded.map_or(RESPONSE_LIMIT, |()| lease / 2)) => {}
            }
        }
    }

    async fn record(&self, executor: impl PgExecutor<'_>, StepRequest { lease, id, operation, parent, result, receipt }: &StepRequest) -> Result<Option<Answer>, JobsError> {
        let kind = match operation {
            Operation::Step { .. } => "step",
            Operation::Effect { .. } => "effect",
            Operation::Sleep { .. } => "sleep",
            Operation::Wait { .. } => "wait",
            Operation::Completion => "completion",
        };
        let (result, delay) = (result.as_deref().map(Json), operation.delay());
        Ok(ask!(
            self.postgres.schema(),
            executor,
            "jobs.record_step($1, $2, $3, $4::jobs.operation_kind, $5, $6, $7, $8, $9)",
            lease.id,
            lease.delivery,
            id,
            kind,
            operation.name(),
            parent,
            result,
            delay,
            receipt.as_deref()
        ))
    }

    async fn record_worker(&self, WorkerRecord { id, config, activity }: &WorkerRecord, lease: Duration, within: Duration) -> Result<(), JobsError> {
        let (now, activity) = (Instant::now(), activity.borrow().clone());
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
            handling: activity.handling.into_keys().collect(),
            settling: activity.settling.into_iter().collect(),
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
        let WorkerRecord { config, .. } = worker;
        self.presence.get_or_try_init(|| self.record_worker(worker, config.lease.get(), lease_request_timeout(config))).await?;
        let (group, from) = self.group.as_ref().map_or(("", None), |(group, from)| (group.as_str(), Some(from.to_string())));
        let (process, release) = config.origin.as_ref().map(|WorkerOrigin { process, release }| (process.as_str(), release.as_str())).unzip();
        let attempts = i32::try_from(config.retry.attempts.get()).unwrap_or(i32::MAX);
        let leasing = async |connection: &mut PgConnection| -> Result<LeaseAnswer, JobsError> {
            let (is_repeated, deliveries) = (request.submitted().is_some(), request.submit());
            Ok(ask!(
                self.postgres.schema(),
                connection,
                "jobs.lease($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                &self.name,
                deliveries,
                attempts,
                config.lease.get(),
                config.version.as_deref(),
                group,
                from.as_deref(),
                process,
                release,
                is_repeated
            ))
        };
        let LeaseAnswer { grants, due } = with_connection(self.postgres.leases(), lease_request_timeout(config), leasing).await?;
        let poll_interval = config.poll_interval.get();
        let due = due.map(|due| due.unsigned_abs().min(if due.is_negative() { poll_interval } else { Duration::MAX }));
        let polled = (!*self.heard.borrow()).then_some(poll_interval);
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
        recording.await?.ok_or_else(|| step.lease.revoked(CancellationReason::Suspended))
    }

    async fn observe(&self, worker: &WorkerRecord) {
        let mut activity = worker.activity.clone();
        let ended = async { while activity.changed().await.is_ok() {} };
        _ = select(pin!(ended), pin!(self.report(worker))).await;
        drop(self.record_worker(worker, Duration::ZERO, RESPONSE_LIMIT).await);
    }
}

#[derive(Deserialize)]
struct LeaseAnswer {
    grants: Vec<LeaseGrant>,
    due: Option<SignedDuration>,
}

#[derive(Serialize)]
struct Update<'change> {
    #[serde(flatten)]
    lease: &'change Lease,
    #[serde(flatten)]
    change: &'change DeliveryChange,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn lease_request_timeout(config: &WorkerConfig) -> Duration { (config.lease.get() / 4).clamp(RESPONSE_LIMIT, REQUEST_LIMIT) }

async fn drain_progress(activity: &mut watch::Receiver<WorkerActivity>) {
    while activity.changed().await.is_ok() {
        if activity.borrow().draining.is_some() {
            return;
        }
    }
    pending().await
}
