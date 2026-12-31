use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;
use serde_with::{As, SerializeAs};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{CancellationReason, DeadLetterCause, Envelope, Lease};
use crate::operation::{Answer, Operation, Reservation};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, request: &LeaseRequest, worker: &WorkerRecord) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], worker: &WorkerRecord) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send;

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<Answer, JobsError>> + Send;

    fn observe(&self, worker: &WorkerRecord) -> impl Future<Output = ()> + Send;
}

// --- [WORKERS]

#[derive(Debug)]
pub(crate) struct WorkerRecord {
    pub(crate) id: Uuid,
    pub(crate) config: Arc<WorkerConfig>,
    pub(crate) activity: watch::Receiver<WorkerActivity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkerActivity {
    pub slots: u16,
    pub settled: u64,
    pub handled: Duration,
    pub handling: BTreeMap<Uuid, Instant>,
    pub settling: BTreeSet<Uuid>,
    pub is_leasing: bool,
    pub draining: Option<Draining>,
}

impl WorkerActivity {
    pub fn handling_time(&self, now: Instant) -> Duration { self.handled + self.handling.values().map(|started| now.saturating_duration_since(*started)).sum::<Duration>() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Draining {
    pub handling_until: Instant,
    pub until: Instant,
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
    pub(crate) grants: Vec<LeaseGrant>,
    pub(crate) next_visible: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct LeaseGrant {
    pub(crate) envelope: Envelope,
    pub(crate) remaining: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "change", rename_all = "lowercase")]
pub(crate) enum DeliveryChange {
    Renew,
    Done,
    Release,
    Expire,
    Retry {
        #[serde(serialize_with = "jiff::fmt::serde::unsigned_duration::required::serialize")]
        delay: Duration,
        #[serde(serialize_with = "As::<Option<WithoutNul>>::serialize")]
        reason: Option<String>,
    },
    Dead {
        cause: DeadLetterCause,
        #[serde(serialize_with = "As::<Option<WithoutNul>>::serialize")]
        reason: Option<String>,
    },
}

struct WithoutNul;

impl SerializeAs<String> for WithoutNul {
    fn serialize_as<S: Serializer>(text: &String, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(&text.replace('\0', "\u{FFFD}")) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LeaseStatus {
    Applied,
    Busy,
    Lost,
    Diverged,
}

// --- [SCHEDULES]

#[derive(Debug, Clone, Copy, Deserialize)]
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
    pub(crate) fn answer(&self, result: Option<Box<RawValue>>, unknown: bool, receipt: Option<String>) -> Result<Answer, JobsError> {
        match (result, self.operation.suspends()) {
            (Some(result), _) => Ok(Answer::Recorded(result)),
            (None, false) => Ok(Answer::Opened(Reservation { key: self.id, unknown, receipt })),
            (None, true) => Err(self.lease.revoked(CancellationReason::Suspended)),
        }
    }
}
