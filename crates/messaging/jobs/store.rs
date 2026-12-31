use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use serde_with::{As, SerializeAs};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{DeadLetterCause, Envelope, Lease};
use crate::operation::{Answer, Operation, Reservation};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store: Send + Sync + 'static {
    fn lease(&self, request: &LeaseRequest, worker: &WorkerRecord) -> impl Future<Output = Result<Leased, JobsError>> + Send;

    fn update(&self, changes: &[(Lease, DeliveryChange)], worker: &WorkerRecord) -> impl Future<Output = Result<Vec<LeaseStatus>, JobsError>> + Send;

    fn enqueue_scheduled(&self, name: &str, due: Option<Timestamp>) -> impl Future<Output = Result<ScheduleState, JobsError>> + Send;

    fn record_step(&self, step: &StepRequest) -> impl Future<Output = Result<StepRecord, JobsError>> + Send;

    fn observe(&self, worker: &WorkerRecord) -> impl Future<Output = ()> + Send;

    #[cfg(feature = "postgres")]
    fn postgres(&self) -> Option<&crate::Postgres> { None }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "postgres", derive(serde::Deserialize), serde(rename_all = "lowercase"))]
pub(crate) enum LeaseStatus {
    Applied,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "Jobs in memory are locked by nobody else"))]
    Busy,
    Lost,
    Diverged,
}

// --- [SCHEDULES]

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "postgres", derive(serde::Deserialize))]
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

#[derive(Debug)]
pub(crate) enum StepRecord {
    Answered(Answer),
    Suspended,
}

impl StepRequest {
    pub(crate) fn record(&self, result: Option<Box<RawValue>>, unknown: bool, receipt: Option<String>) -> StepRecord {
        match (result, self.operation.suspends()) {
            (Some(result), _) => StepRecord::Answered(Answer::Recorded(result)),
            (None, false) => StepRecord::Answered(Answer::Opened(Reservation { key: self.id, unknown, receipt })),
            (None, true) => StepRecord::Suspended,
        }
    }
}
