mod operations;
mod queue;
mod relay;
pub mod schema;
pub mod statistics;
mod transactions;

use core::convert::identity;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::{Arc, OnceLock};

use sqlx::postgres::{PgConnectOptions, PgListener, PgNotification, PgPoolOptions};
use sqlx::{PgConnection, PgPool};
use tokio::sync::watch;
use tokio::time::error::Elapsed;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;

use self::queue::QueueConsumer;
pub use self::relay::{ConflictResolution, ConflictingMessage, OutboxRelay, RelayGroup};
use self::schema::Schema;
use crate::errors::{ErrorCode, JobsError};
use crate::job::InitialPosition;
use crate::worker::{Worker, WorkerConfig};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_LIMIT: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Postgres(Arc<Database>);

#[derive(Debug)]
struct Database {
    pool: PgPool,
    leases: PgPool,
    schema: Schema,
    listener: OnceLock<AbortOnDropHandle<()>>,
    maintenance: OnceLock<AbortOnDropHandle<()>>,
    subscriptions: Arc<Subscriptions>,
}

#[derive(Debug, Default)]
struct Subscriptions {
    queues: watch::Sender<BTreeMap<String, watch::Sender<()>>>,
    heard: watch::Sender<BTreeSet<String>>,
}

impl From<sqlx::Error> for JobsError {
    fn from(source: sqlx::Error) -> Self {
        let code = match &source {
            sqlx::Error::Database(error) => match error.code().as_deref().map(str::as_bytes) {
                Some(b"JB001") => ErrorCode::LeaseExpired,
                Some(b"JB002") => ErrorCode::UnknownQueue,
                Some(b"JB003") => ErrorCode::InvalidArgument,
                Some(b"JB004") => ErrorCode::NonDeterministic,
                Some(b"JB005") => ErrorCode::WrongQueueKind,
                Some(b"JB006") => ErrorCode::QueueRetired,
                Some(b"25P03" | b"25P04" | b"3D000" | [b'0', b'8', ..] | [b'4', b'0', ..] | [b'5', b'3' | b'5' | b'7' | b'8', ..]) => ErrorCode::Unavailable,
                Some(_) | None => ErrorCode::Refused,
            },
            sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::PoolTimedOut | sqlx::Error::WorkerCrashed | sqlx::Error::BeginFailed => ErrorCode::Unavailable,
            _ => ErrorCode::Refused,
        };
        Self::Store { code, source: Arc::new(source) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKERS]

impl Postgres {
    pub const DEFAULT_POOL_CONNECTIONS: u32 = 4;

    pub async fn connect_with(options: PgConnectOptions) -> Result<Self, JobsError> {
        let postgres = Self::new(PgPoolOptions::new().max_connections(Self::DEFAULT_POOL_CONNECTIONS).connect_lazy_with(options), Schema::default());
        drop(postgres.0.leases.acquire().await?);
        Ok(postgres)
    }

    #[must_use]
    pub fn new(pool: PgPool, schema: Schema) -> Self {
        let leases = PgPoolOptions::new().max_connections(Self::DEFAULT_POOL_CONNECTIONS).connect_lazy_with((*pool.connect_options()).clone());
        Self(Arc::new(Database { pool, leases, schema, listener: OnceLock::new(), maintenance: OnceLock::new(), subscriptions: Arc::default() }))
    }

    #[must_use]
    pub fn pool(&self) -> &PgPool { &self.0.pool }

    #[must_use]
    pub fn schema(&self) -> &Schema { &self.0.schema }

    #[must_use]
    pub fn with_notifications(self, direct: PgConnectOptions) -> Self {
        self.0.listener.get_or_init(|| {
            let (pool, schema, subscriptions) = (self.0.pool.clone(), self.0.schema.clone(), Arc::clone(&self.0.subscriptions));
            AbortOnDropHandle::new(tokio::spawn(async move {
                let listening = async {
                    loop {
                        let Err(error) = subscriptions.listen(&direct, &schema).await;
                        subscriptions.heard.send_replace(BTreeSet::new());
                        subscriptions.queues.borrow().values().for_each(|workers| workers.send_replace(()));
                        tracing::warn!(%error, "PostgreSQL job notifications interrupted");
                        sleep(WorkerConfig::default().poll_interval.get()).await;
                    }
                };
                let _closed = pool.close_event().do_until(listening).await;
            }))
        });
        self
    }

    #[must_use]
    pub fn queue(&self, name: String, config: WorkerConfig) -> Worker { self.worker(name, None, config) }

    #[must_use]
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: WorkerConfig) -> Worker { self.worker(name, Some((group, from)), config) }

    fn worker(&self, name: String, group: Option<(String, InitialPosition)>, config: WorkerConfig) -> Worker {
        self.0.maintenance.get_or_init(|| {
            let (pool, leases, schema) = (self.0.pool.clone(), self.0.leases.clone(), self.0.schema.clone());
            AbortOnDropHandle::new(tokio::spawn(async move {
                let _closed = pool.close_event().do_until(schema.keep_maintained(&leases)).await;
                leases.close().await;
            }))
        });
        let changed = self.0.subscriptions.subscribe(&name);
        let consumer = QueueConsumer { postgres: self.clone(), name, group, poll_interval: config.poll_interval.get(), limit: config.lease.get() };
        let mut worker = Worker::spawn(consumer, changed, config);
        worker.postgres = Some(self.clone());
        worker
    }

    fn hears(&self, queue: &str) -> bool { self.0.subscriptions.heard.borrow().contains(queue) }
}

const fn is_unanswered(source: &sqlx::Error) -> bool { matches!(source, sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) | sqlx::Error::WorkerCrashed) }

async fn ask<T, E>(pool: &PgPool, limit: Duration, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, JobsError>
where JobsError: From<E> {
    let until = Instant::now() + limit;
    let mut connection = timeout_at(until, pool.acquire()).await.map_err(timed_out)??;
    let answer = timeout_at(until, question(&mut connection)).await.map_err(|elapsed| timed_out(elapsed).into()).and_then(|answer| Ok(answer?));
    if let Err(JobsError::Store { source, .. }) = &answer
        && is_unanswered(source)
    {
        connection.close_on_drop();
    }
    answer.inspect_err(|error| tracing::warn!(%error, "Job store did not answer"))
}

async fn bounded<T, E: From<sqlx::Error>>(request: impl Future<Output = Result<T, E>>) -> Result<T, JobsError>
where JobsError: From<E> {
    Ok(timeout(REQUEST_LIMIT, request).await.map_err(|elapsed| timed_out(elapsed).into()).and_then(identity)?)
}

fn timed_out(elapsed: Elapsed) -> sqlx::Error { sqlx::Error::Io(std::io::Error::new(ErrorKind::TimedOut, elapsed)) }

// --- [NOTIFICATIONS]

impl Subscriptions {
    fn subscribe(&self, queue: &str) -> watch::Receiver<()> {
        self.queues.send_modify(|queues| _ = queues.entry(queue.to_owned()).or_default());
        self.queues.borrow().get(queue).map_or_else(|| watch::Sender::default().subscribe(), watch::Sender::subscribe)
    }

    async fn listen(&self, direct: &PgConnectOptions, schema: &Schema) -> Result<!, JobsError> {
        let mut listener = listener(direct).await?;
        let mut subscribed = self.queues.subscribe();
        loop {
            let names = subscribed.borrow_and_update().keys().cloned().collect::<BTreeSet<_>>();
            let added = names.difference(&self.heard.borrow()).cloned().map(Some).collect::<Vec<_>>();
            schema.listen(&mut listener, &added).await?;
            self.heard.send_replace(names);
            let wake = |queue: &str| self.queues.borrow().get(queue).into_iter().for_each(|workers| workers.send_replace(()));
            added.iter().flatten().for_each(|queue| wake(queue));
            loop {
                tokio::select! {
                    _ = subscribed.changed() => break,
                    received = timeout(REQUEST_LIMIT, received(&mut listener)) => match received {
                        Ok(notification) => wake(notification?.payload()),
                        Err(Elapsed { .. }) => break,
                    },
                }
            }
        }
    }
}

async fn listener(options: &PgConnectOptions) -> Result<PgListener, JobsError> {
    let dedicated = PgPoolOptions::new().max_connections(1).acquire_timeout(REQUEST_LIMIT).connect_lazy_with(options.clone());
    let mut listener = bounded(PgListener::connect_with(&dedicated)).await?;
    listener.eager_reconnect(false);
    Ok(listener)
}

impl Schema {
    async fn listen(&self, listener: &mut PgListener, queues: &[Option<String>]) -> Result<(), JobsError> {
        let channels = sqlx::query_scalar::<_, String>(self.sql("SELECT jobs.channel(queue) FROM unnest($1::text[]) queue")).bind(queues);
        let channels = bounded(channels.fetch_all(&mut *listener)).await?;
        bounded(listener.listen_all(channels.iter().map(String::as_str))).await
    }
}

async fn received(listener: &mut PgListener) -> Result<PgNotification, sqlx::Error> { listener.try_recv().await?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into())) }
