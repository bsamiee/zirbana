mod operations;
mod queue;
mod relay;
pub mod schema;
pub mod statistics;
mod transactions;

use core::mem::DropGuard;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::sync::{Arc, OnceLock};

use backon::{ConstantBuilder, Retryable};
use futures::future::{OptionFuture, join};
use sqlx::postgres::{PgConnectOptions, PgListener, PgNotification, PgPoolOptions};
use sqlx::{Acquire, Connection, PgConnection, PgPool};
use tokio::sync::{SetOnce, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;

use self::queue::QueueConsumer;
pub use self::relay::{ConflictResolution, ConflictingMessage, OutboxRelay, RelayGroup};
use self::schema::Schema;
use crate::errors::{ErrorCode, JobsError};
use crate::job::InitialPosition;
use crate::worker::{Worker, WorkerConfig};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_LIMIT: Duration = Duration::from_secs(30);
const RESPONSE_LIMIT: Duration = Duration::from_secs(1);
const SILENCE_LIMIT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Postgres(Arc<Database>);

#[derive(Debug)]
struct Database {
    pool: PgPool,
    leases: PgPool,
    schema: Schema,
    subscriptions: Arc<Subscriptions>,
    upkeep: OnceLock<AbortOnDropHandle<()>>,
}

#[derive(Debug, Default)]
struct Subscriptions {
    direct: SetOnce<PgConnectOptions>,
    queues: watch::Sender<BTreeMap<String, Subscription>>,
}

#[derive(Debug, Default)]
struct Subscription {
    workers: watch::Sender<()>,
    is_heard: bool,
}

impl From<sqlx::Error> for JobsError {
    fn from(cause: sqlx::Error) -> Self { Self::Store { code: ErrorCode::from(&cause), cause: Arc::new(cause) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WORKERS]

impl Postgres {
    pub const CONNECTIONS: u32 = 8;

    pub async fn connect_with(options: PgConnectOptions) -> Result<Self, JobsError> {
        let pool = PgPoolOptions::new().max_connections(Self::CONNECTIONS / 2).connect_with(named(&options)).await?;
        Ok(Self::new(pool, Schema::default()))
    }

    #[must_use]
    pub fn new(pool: PgPool, schema: Schema) -> Self {
        let leases = PgPoolOptions::new().max_connections(Self::CONNECTIONS / 2).test_before_acquire(false).before_acquire(|connection, used| {
            Box::pin(async move {
                let ping = OptionFuture::from((used.idle_for > RESPONSE_LIMIT).then(|| within(RESPONSE_LIMIT, connection.ping())));
                ping.await.transpose().map(|_| true)
            })
        });
        let leases = leases.connect_lazy_with(named(&pool.connect_options()));
        Self(Arc::new(Database { pool, leases, schema, subscriptions: Arc::default(), upkeep: OnceLock::new() }))
    }

    #[must_use]
    pub fn pool(&self) -> &PgPool { &self.0.pool }

    #[must_use]
    pub fn schema(&self) -> &Schema { &self.0.schema }

    #[must_use]
    pub fn with_notifications(self, direct: PgConnectOptions) -> Self {
        drop(self.0.subscriptions.direct.set(direct));
        self
    }

    #[must_use]
    pub fn queue(&self, name: String, config: WorkerConfig) -> Worker { self.worker(name, String::new(), None, config) }

    #[must_use]
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: WorkerConfig) -> Worker { self.worker(name, group, Some(from), config) }

    fn worker(&self, name: String, group: String, from: Option<InitialPosition>, config: WorkerConfig) -> Worker {
        self.0.upkeep.get_or_init(|| {
            let (pool, leases, schema, subscriptions) = (self.0.pool.clone(), self.0.leases.clone(), self.0.schema.clone(), Arc::clone(&self.0.subscriptions));
            AbortOnDropHandle::new(tokio::spawn(async move {
                let _closed = Box::pin(pool.close_event().do_until(join(schema.keep_maintained(&leases), subscriptions.follow(&schema)))).await;
                let closing = leases.close();
                subscriptions.wake(false, |_| true);
                closing.await;
            }))
        });
        let changed = self.0.subscriptions.subscribe(&name);
        let mut worker = Worker::spawn(QueueConsumer { postgres: self.clone(), name, group, from }, changed, config);
        worker.postgres = Some(self.clone());
        worker
    }

    fn leases(&self) -> &PgPool {
        self.0.leases.set_connect_options(named(&self.0.pool.connect_options()));
        &self.0.leases
    }

    fn hears(&self, queue: &str) -> bool { self.0.subscriptions.queues.borrow().get(queue).is_some_and(|subscription| subscription.is_heard) }
}

// --- [REQUESTS]

fn named(options: &PgConnectOptions) -> PgConnectOptions { options.clone().application_name(options.get_application_name().unwrap_or(env!("CARGO_PKG_NAME"))) }

async fn ask<T, E>(pool: &PgPool, limit: Duration, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, JobsError>
where JobsError: From<E> {
    let until = Instant::now() + limit;
    let asking = async {
        let connection = timeout_at(until, pool.acquire()).await.unwrap_or(Err(sqlx::Error::PoolTimedOut))?;
        let mut connection = DropGuard::new(connection, |mut connection| connection.close_on_drop());
        let answer = question(&mut connection).await;
        drop(tokio::spawn(timeout(RESPONSE_LIMIT, DropGuard::dismiss(connection).return_to_pool())));
        Ok::<_, JobsError>(answer?)
    };
    within(limit, asking).await.inspect_err(|error| tracing::warn!(error = %Report::new(error), "Job store request failed"))
}

async fn until_answered<T, Asked: Future<Output = Result<T, JobsError>>>(asking: impl FnMut() -> Asked) -> Result<T, JobsError> {
    asking.retry(ConstantBuilder::new().without_max_times()).when(JobsError::is_transient).await
}

async fn bounded<T, E: From<sqlx::Error>>(request: impl Future<Output = Result<T, E>>) -> Result<T, JobsError>
where JobsError: From<E> {
    Ok(within(REQUEST_LIMIT, request).await?)
}

async fn within<T, E: From<sqlx::Error>>(limit: Duration, request: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    timeout(limit, request).await.unwrap_or_else(|elapsed| Err(sqlx::Error::from(io::Error::from(elapsed)).into()))
}

// --- [NOTIFICATIONS]

impl Subscriptions {
    fn subscribe(&self, queue: &str) -> watch::Receiver<()> {
        let mut changed = watch::Sender::default().subscribe();
        self.queues.send_if_modified(|queues| {
            queues.retain(|_, subscription| !subscription.workers.is_closed());
            let subscription = queues.entry(queue.to_owned()).or_default();
            changed = subscription.workers.subscribe();
            !subscription.is_heard
        });
        changed
    }

    fn wake(&self, is_heard: bool, selects: impl Fn(&str) -> bool) {
        self.queues.send_if_modified(|queues| {
            queues.iter_mut().filter(|(queue, _)| selects(queue)).for_each(|(_, subscription)| {
                subscription.is_heard = is_heard;
                subscription.workers.send_replace(());
            });
            false
        });
    }

    async fn follow(&self, schema: &Schema) -> ! {
        let direct = self.direct.wait().await;
        loop {
            let started = Instant::now();
            let Err(error) = self.listen(direct, schema).await;
            self.wake(false, |_| true);
            tracing::warn!(error = %Report::new(&error), "PostgreSQL job notifications interrupted");
            sleep_until(started + REQUEST_LIMIT).await;
        }
    }

    async fn listen(&self, direct: &PgConnectOptions, schema: &Schema) -> Result<!, JobsError> {
        let mut listener = listener(direct).await?;
        let mut subscribed = self.queues.subscribe();
        loop {
            let unheard = subscribed.borrow_and_update().iter().filter(|(_, subscription)| !subscription.is_heard).map(|(queue, _)| Some(queue.clone())).collect::<Vec<_>>();
            schema.listen(&mut listener, &unheard).await?;
            self.wake(true, |queue| unheard.iter().flatten().any(|added| added == queue));
            loop {
                tokio::select! {
                    _ = subscribed.changed() => break,
                    notification = received(&mut listener) => {
                        let notification = notification?;
                        self.wake(true, |queue| queue == notification.payload());
                    }
                }
            }
        }
    }
}

async fn listener(options: &PgConnectOptions) -> Result<PgListener, JobsError> {
    let dedicated = PgPoolOptions::new().max_connections(1).connect_lazy_with(named(options));
    let mut listener = bounded(PgListener::connect_with(&dedicated)).await?;
    listener.eager_reconnect(false);
    Ok(listener)
}

impl Schema {
    async fn listen(&self, listener: &mut PgListener, queues: &[Option<String>]) -> Result<(), JobsError> {
        let channels = sqlx::query_scalar::<_, String>(self.sql("SELECT jobs.channel(queue) FROM unnest($1::text[]) queue")).bind(queues);
        let listening = async {
            let channels = channels.fetch_all(&mut *listener).await?;
            listener.listen_all(channels.iter().map(String::as_str)).await
        };
        Ok(within(SILENCE_LIMIT, listening).await?)
    }
}

async fn received(listener: &mut PgListener) -> Result<PgNotification, sqlx::Error> {
    loop {
        match timeout(SILENCE_LIMIT, listener.try_recv()).await {
            Ok(received) => break received?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into())),
            Err(_silent) => within(SILENCE_LIMIT, async { Acquire::acquire(&mut *listener).await?.ping().await }).await?,
        }
    }
}
