use core::num::NonZero;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, postgres::PgBindIterExt, types::Json};
use uuid::Uuid;

use super::schema::Schema;
use crate::configuration::WorkerOrigin;
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    #[must_use]
    pub fn needs(&self, is_leaving: impl Fn(&WorkerOrigin) -> bool) -> bool { !self.origins.is_empty() && self.origins.iter().all(is_leaving) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub async fn statistics(&self, executor: impl PgExecutor<'_>) -> Result<Statistics, JobsError> {
        let Json(statistics) = sqlx::query_scalar(self.sql("SELECT jobs.statistics()")).fetch_one(executor).await?;
        Ok(statistics)
    }

    pub async fn backlog(&self, executor: impl PgExecutor<'_>, at_most: NonZero<u32>) -> Result<Vec<Backlog>, JobsError> {
        let backlog = sqlx::query_scalar(self.sql("SELECT * FROM jobs.backlog($1)")).bind(i32::try_from(at_most.get()).unwrap_or(i32::MAX));
        Ok(backlog.fetch_all(executor).await?.into_iter().map(|Json(queue)| queue).collect())
    }

    pub async fn open_work(&self, executor: impl PgExecutor<'_>) -> Result<Vec<OpenWork>, JobsError> {
        let work = sqlx::query_scalar(self.sql("SELECT * FROM jobs.open_work()")).fetch_all(executor).await?;
        Ok(work.into_iter().map(|Json(runs)| runs).collect())
    }

    pub async fn drain(&self, executor: impl PgExecutor<'_>, origins: &[WorkerOrigin]) -> Result<(), JobsError> { self.mark(executor, origins, true).await }

    pub async fn resume(&self, executor: impl PgExecutor<'_>, origins: &[WorkerOrigin]) -> Result<(), JobsError> { self.mark(executor, origins, false).await }

    async fn mark(&self, executor: impl PgExecutor<'_>, origins: &[WorkerOrigin], drains: bool) -> Result<(), JobsError> {
        let marking = sqlx::query(self.sql("SELECT jobs.drain($1, $2, $3)")).bind(origins.iter().map(|origin| origin.process.as_str()).bind_iter());
        Ok(marking.bind(origins.iter().map(|origin| origin.release.as_str()).bind_iter()).bind(drains).execute(executor).await.map(drop)?)
    }

    pub async fn run_schedules(&self, executor: impl PgExecutor<'_>, run: bool) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.run_schedules($1)")).bind(run).fetch_one(executor).await?)
    }
}
