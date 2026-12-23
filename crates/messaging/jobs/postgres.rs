mod consumer_group;
mod notifications;
mod producer;
pub(crate) mod queue;
mod relay;
mod retention;
pub mod schema;
mod statistics;
mod workflow;

use core::time::Duration;
use std::sync::{Arc, OnceLock};

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;

use self::consumer_group::ConsumerGroupMember;
use self::notifications::Subscriptions;
use self::producer::SendBatcher;
use self::queue::{QueueConsumer, Target};
pub use self::relay::{ConflictResolution, ConflictingMessage, OutboxRelay, RelayOutcome};
pub use self::retention::Expired;
use self::schema::Schema;
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::queue::QueueKind;
use crate::stream::InitialPosition;
use crate::worker::driver::Store;
use crate::worker::state_machine::{DEFAULT_LEASE, POLL_INTERVAL};
use crate::worker::{Worker, WorkerConfig};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Postgres(Arc<Database>);

#[derive(Debug)]
struct Database {
    pool: PgPool,
    schema: Schema,
    batcher: OnceCell<SendBatcher>,
    listener: OnceLock<AbortOnDropHandle<()>>,
    subscriptions: Arc<Subscriptions>,
}

#[derive(Debug, Clone)]
struct TimeLimits {
    begin: Arc<str>,
    deadline: Duration,
}

impl From<&sqlx::Error> for ErrorCode {
    fn from(error: &sqlx::Error) -> Self {
        match error {
            sqlx::Error::Database(source) => match source.code().as_deref().map(str::as_bytes) {
                Some(b"JB001") => Self::LeaseExpired,
                Some(b"JB002") => Self::UnknownQueue,
                Some(b"JB003") => Self::InvalidArgument,
                Some(b"JB004") => Self::NonDeterministic,
                Some(b"JB005") => Self::WrongQueueKind,
                Some([b'0', b'8', ..]) => Self::Unreachable,
                Some([b'4', b'0', ..]) => Self::Rollback,
                Some([b'5', b'3', ..]) => Self::Resources,
                Some([b'5', b'5', ..]) => Self::Unavailable,
                Some(b"25P03" | b"25P04" | [b'5', b'7', ..]) => Self::OperatorIntervention,
                Some([b'5', b'8', ..]) => Self::System,
                Some(_) | None => Self::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed => Self::Unreachable,
            sqlx::Error::PoolClosed => Self::Closed,
            _ => Self::Refused,
        }
    }
}

impl From<sqlx::Error> for JobsError {
    fn from(source: sqlx::Error) -> Self { Self::Store { code: ErrorCode::from(&source), source: Arc::new(source) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Postgres {
    pub const DEFAULT_POOL_CONNECTIONS: u32 = 4;

    pub async fn connect_with(options: PgConnectOptions) -> Result<Self, JobsError> {
        Ok(Self::new(PgPoolOptions::new().max_connections(Self::DEFAULT_POOL_CONNECTIONS).connect_with(options).await?, Schema::default()))
    }

    #[must_use]
    pub fn new(pool: PgPool, schema: Schema) -> Self { Self(Arc::new(Database { pool, schema, batcher: OnceCell::new(), listener: OnceLock::new(), subscriptions: Arc::default() })) }

    #[must_use]
    pub fn pool(&self) -> &PgPool { &self.0.pool }

    #[must_use]
    pub fn schema(&self) -> &Schema { &self.0.schema }

    #[must_use]
    pub fn with_notifications(self, direct: PgConnectOptions) -> Self {
        self.0.listener.get_or_init(|| {
            let (pool, schema, subscriptions) = (self.0.pool.clone(), self.0.schema.clone(), Arc::clone(&self.0.subscriptions));
            let direct = PgPoolOptions::new().max_connections(1).connect_lazy_with(direct);
            AbortOnDropHandle::new(tokio::spawn(async move {
                let mut closed = pool.close_event();
                drop(
                    closed
                        .do_until(async {
                            while !pool.is_closed() {
                                subscriptions.listen(&direct, &schema).await.err().into_iter().for_each(|error| tracing::warn!(%error, "PostgreSQL job notifications interrupted"));
                                sleep(POLL_INTERVAL).await;
                            }
                        })
                        .await,
                );
                direct.close().await;
            }))
        });
        self
    }

    #[must_use]
    pub fn queue(&self, name: String, config: WorkerConfig) -> Worker { self.worker(Target::Queue { name, version: config.version.clone() }, QueueKind::Queue, config) }

    #[must_use]
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: WorkerConfig) -> Worker {
        let member = ConsumerGroupMember::new(self.schema().clone(), name, group, from, &config);
        self.worker(Target::Stream(Box::new(member)), QueueKind::Stream, config)
    }

    fn worker(&self, target: Target, kind: QueueKind, config: WorkerConfig) -> Worker {
        let changed = self.0.subscriptions.subscribe(target.name());
        let consumer = QueueConsumer::new(self.clone(), target, &config);
        Worker::spawn(Store::Postgres { consumer, changed }, kind, config)
    }
}

// --- [TIME_LIMITS]

impl Default for TimeLimits {
    fn default() -> Self { Self::new(DEFAULT_LEASE, POLL_INTERVAL) }
}

impl TimeLimits {
    fn from_config(config: &WorkerConfig) -> Self { Self::new(config.lease.map_or(DEFAULT_LEASE, PositiveDuration::get), config.poll_interval.map_or(POLL_INTERVAL, PositiveDuration::get)) }

    fn new(lease: Duration, poll: Duration) -> Self {
        let millis = |duration: Duration| duration.as_millis().clamp(1, i32::MAX.cast_unsigned().into());
        let lock = millis(poll.min(lease / 4));
        let statement = millis(lease / 2);
        Self { begin: format!("BEGIN; SET LOCAL lock_timeout = '{lock}ms'; SET LOCAL statement_timeout = '{statement}ms'").into(), deadline: lease }
    }

    async fn begin(&self, pool: &PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, JobsError> {
        Ok(timeout(self.deadline, pool.begin_with(AssertSqlSafe(self.begin.as_ref()))).await.map_err(timed_out)??)
    }

    async fn bound<T>(&self, call: impl Future<Output = Result<T, sqlx::Error>>) -> Result<T, JobsError> { Ok(timeout(self.deadline, call).await.map_err(timed_out)??) }

    async fn run<T, E: Into<JobsError>>(&self, pool: &PgPool, call: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, JobsError> {
        let until = Instant::now() + self.deadline;
        let mut transaction = self.begin(pool).await?;
        let answered = timeout_at(until, call(&mut transaction)).await.map_err(timed_out)?.map_err(Into::into)?;
        settle_transaction(transaction, until.saturating_duration_since(Instant::now())).await?;
        Ok(answered)
    }
}

pub(crate) async fn commit(transaction: sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), JobsError> { settle_transaction(transaction, DEFAULT_LEASE).await }

async fn settle_transaction(transaction: sqlx::Transaction<'_, sqlx::Postgres>, deadline: Duration) -> Result<(), JobsError> {
    let written = timeout(deadline, transaction.commit()).await.map_err(timed_out).and_then(core::convert::identity);
    match written {
        Ok(()) => Ok(()),
        Err(source)
            if matches!(ErrorCode::from(&source), ErrorCode::Unreachable | ErrorCode::OperatorIntervention | ErrorCode::System)
                || source.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("40003") =>
            Err(JobsError::CommitUnknown { source: Arc::new(source) }),
        Err(source) => Err(source.into()),
    }
}

fn timed_out(elapsed: tokio::time::error::Elapsed) -> sqlx::Error { sqlx::Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, elapsed)) }
