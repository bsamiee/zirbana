use core::{iter, num::NonZero, time::Duration};
use std::sync::OnceLock;

use jiff::Timestamp;
use serde_json::value::RawValue;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::errors::JobsError;
use crate::job::{DeadLetterCause, Envelope, Lease};
use crate::worker::workflow::{Answer, Operation, Reservation};
use crate::worker::{Draining, WorkerConfig};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, request: &LeaseRequest, config: &WorkerConfig) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], config: &WorkerConfig) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send;

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<Answer, JobsError>> + Send;

    #[cfg(feature = "postgres")]
    fn postgres(&self) -> Option<&crate::Postgres> { None }

    fn observe_draining(&self, _worker: Uuid, _states: watch::Receiver<Option<Draining>>, _config: &WorkerConfig) -> impl Future<Output = ()> + Send { async {} }
}

// --- [LEASES]

#[derive(Debug)]
pub(crate) struct LeaseRequest {
    slots: NonZero<u16>,
    submitted: OnceLock<Vec<Uuid>>,
}

impl LeaseRequest {
    pub(crate) const fn new(slots: NonZero<u16>) -> Self { Self { slots, submitted: OnceLock::new() } }

    pub(crate) fn submit(&self) -> &[Uuid] { self.submitted.get_or_init(|| iter::repeat_with(Uuid::now_v7).take(NonZero::<usize>::from(self.slots).get()).collect()) }

    pub(crate) fn submitted(&self) -> Option<&[Uuid]> { self.submitted.get().map(Vec::as_slice) }
}

#[derive(Debug)]
pub(crate) struct Leased {
    pub(crate) envelopes: Vec<Envelope>,
    pub(crate) next_visible: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum DeliveryChange {
    Renew,
    Done,
    Release,
    #[display("retry")]
    Retry {
        delay: Duration,
        reason: Option<String>,
    },
    #[display("{cause}")]
    Dead {
        cause: DeadLetterCause,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
pub(crate) enum LeaseStatus {
    Applied,
    #[cfg(feature = "postgres")]
    Busy,
    Lost,
    Diverged,
}

// --- [SCHEDULES]

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScheduleState {
    pub(crate) last: Option<Timestamp>,
    pub(crate) clock: Timestamp,
}

// --- [WORKFLOWS]

#[derive(Debug, Clone)]
pub(crate) struct StepRequest {
    pub(crate) lease: Lease,
    pub(crate) id: Uuid,
    pub(crate) parent: Option<Uuid>,
    pub(crate) operation: Operation,
    pub(crate) result: Option<Box<RawValue>>,
    pub(crate) receipt: Option<String>,
}

impl StepRequest {
    pub(crate) fn answer(&self, result: Option<Box<RawValue>>, unknown: bool, receipt: Option<String>) -> Answer {
        match (result, self.operation.suspends()) {
            (Some(result), _) => Answer::Recorded(result),
            (None, false) => Answer::Opened(Reservation { key: self.id, unknown, receipt }),
            (None, true) => Answer::Suspended,
        }
    }
}
