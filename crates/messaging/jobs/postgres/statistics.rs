use core::num::NonZero;
use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, types::Json};
use uuid::Uuid;

use super::ask;
use super::schema::Schema;
use crate::configuration::WorkerOrigin;
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Statistics {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    pub runs_schedules: bool,
    pub queues: Vec<QueueStatistics>,
    pub streams: Vec<StreamStatistics>,
    pub consumer_groups: Vec<GroupStatistics>,
    pub outboxes: Vec<OutboxStatistics>,
    pub workers: Vec<WorkerStatistics>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QueueStatistics {
    pub name: String,
    pub ready: u64,
    pub delayed: u64,
    pub leased: u64,
    pub suspended: u64,
    pub paused: bool,
    pub retired: bool,
    pub dead: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest_ready: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StreamStatistics {
    pub name: String,
    pub paused: bool,
    pub retired: bool,
    pub next_position: i64,
    pub partition_size: u64,
    pub pending: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GroupStatistics {
    pub stream: String,
    pub name: String,
    pub position: i64,
    pub oldest_unfinished: Option<i64>,
    pub blocked: bool,
    pub lag: u64,
    pub dropped: u64,
    pub leased: u64,
    pub paused: bool,
    pub dead: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutboxStatistics {
    pub queue: String,
    pub destination: Option<String>,
    pub is_relayed: bool,
    pub pending: u64,
    pub conflicts: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest_pending: Option<SignedDuration>,
}

// --- [WORKERS]

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkerStatistics {
    pub id: Uuid,
    pub queue: String,
    pub group: Option<String>,
    pub origin: Option<WorkerOrigin>,
    pub replica: Option<String>,
    pub version: Option<String>,
    pub slots: u16,
    pub settled: u64,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub handled: SignedDuration,
    pub handling: Vec<Uuid>,
    pub settling: Vec<Uuid>,
    pub is_leasing: bool,
    pub is_leaving: bool,
    pub drain: Option<WorkerDrain>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkerDrain {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub handling_remaining: SignedDuration,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub remaining: SignedDuration,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Backlog {
    pub queue: String,
    pub group: Option<String>,
    pub ready: u64,
    pub leased: u64,
    pub oldest_ready: Option<SignedDuration>,
    pub next_visible: Option<SignedDuration>,
    pub mean_attempt: Option<SignedDuration>,
    pub origins: Vec<WorkerOrigin>,
    pub workers: Vec<WorkerStatistics>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Throughput {
    pub arrivals_per_second: f64,
    pub mean_attempt: Option<Duration>,
}

impl Backlog {
    #[expect(clippy::cast_precision_loss, reason = "Jobs between two readings are counted in millions at most")]
    pub fn since(&self, former: &Self, elapsed: Duration) -> Throughput {
        let finished = self.workers.iter().map(|worker| {
            let before = former.workers.iter().find(|before| before.id == worker.id);
            let (settled, handled) = before.map_or_default(|before| (before.settled, before.handled));
            [worker.settled.saturating_sub(settled) as f64, worker.handled.saturating_sub(handled).as_secs_f64()]
        });
        let [settled, handled] = finished.fold([0.0; 2], |[settled, handled], [more, longer]| [settled + more, handled + longer]);
        let arrived = (self.ready + self.leased) as f64 + settled - (former.ready + former.leased) as f64;
        Throughput {
            arrivals_per_second: if elapsed.is_zero() { 0.0 } else { arrived.max(0.0) / elapsed.as_secs_f64() },
            mean_attempt: if settled > 0.0 { Duration::try_from_secs_f64(handled / settled).ok() } else { self.mean_attempt.map(SignedDuration::unsigned_abs) },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OpenWork {
    pub queue: String,
    pub group: Option<String>,
    pub version: Option<String>,
    pub leased: u64,
    pub suspended: u64,
    pub waiting: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub next_visible: Option<SignedDuration>,
    pub origins: Vec<WorkerOrigin>,
}

impl OpenWork {
    pub fn needs(&self, is_leaving: impl Fn(&WorkerOrigin) -> bool) -> bool { !self.origins.is_empty() && self.origins.iter().all(is_leaving) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Statistics, JobsError> { Ok(ask!(self, executor, "jobs.statistics()")) }

    pub async fn backlog(&self, executor: impl PgExecutor<'_>, at_most: NonZero<u32>) -> Result<Vec<Backlog>, JobsError> {
        Ok(ask!(self, executor, "array(SELECT jobs.backlog($1))", i32::try_from(at_most.get()).unwrap_or(i32::MAX)))
    }

    pub async fn open_work(&self, executor: impl PgExecutor<'_>) -> Result<Vec<OpenWork>, JobsError> { Ok(ask!(self, executor, "array(SELECT jobs.open_work())")) }

    pub async fn drain(&self, executor: impl PgExecutor<'_>, leaving: &[WorkerOrigin], returning: &[WorkerOrigin]) -> Result<Vec<OpenWork>, JobsError> {
        let open: Vec<OpenWork> = ask!(self, executor, "array(SELECT jobs.drain($1, $2))", Json(leaving), Json(returning));
        Ok(open.into_iter().filter(|runs| runs.needs(|origin| leaving.contains(origin))).collect())
    }

    pub async fn start_schedules(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> { Ok(ask!(self, executor, "jobs.run_schedules(true)")) }

    pub async fn stop_schedules(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> { Ok(ask!(self, executor, "jobs.run_schedules(false)")) }
}
