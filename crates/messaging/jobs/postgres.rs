mod operations;
mod queue;
mod relay;
pub mod schema;
pub mod statistics;
mod transactions;

use core::mem::DropGuard;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;
use std::sync::{Arc, OnceLock};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{OptionFuture, join};
use sqlx::postgres::{PgConnectOptions, PgListener, PgNotification, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};
use tokio::sync::{SetOnce, watch};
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
const RESPONSE_LIMIT: Duration = Duration::from_secs(1);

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
    queues: watch::Sender<BTreeMap<String, watch::Sender<()>>>,
    heard: watch::Sender<BTreeSet<String>>,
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
                let pinged = OptionFuture::from((used.idle_for > RESPONSE_LIMIT).then(|| timeout(RESPONSE_LIMIT, connection.ping()))).await;
                pinged.map_or(Ok(true), |answered| answered.map_err(timed_out).flatten().map(|()| true))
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
    pub fn queue(&self, name: String, config: WorkerConfig) -> Worker { self.worker(name, None, config) }

    #[must_use]
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: WorkerConfig) -> Worker { self.worker(name, Some((group, from)), config) }

    fn worker(&self, name: String, group: Option<(String, InitialPosition)>, config: WorkerConfig) -> Worker {
        self.0.upkeep.get_or_init(|| {
            let (pool, leases, schema, subscriptions) = (self.0.pool.clone(), self.0.leases.clone(), self.0.schema.clone(), Arc::clone(&self.0.subscriptions));
            AbortOnDropHandle::new(tokio::spawn(async move {
                let _closed = Box::pin(pool.close_event().do_until(join(schema.keep_maintained(&leases), subscriptions.follow(&schema)))).await;
                let closing = leases.close();
                subscriptions.interrupt();
                closing.await;
            }))
        });
        let changed = self.0.subscriptions.subscribe(&name);
        let mut worker = Worker::spawn(QueueConsumer { postgres: self.clone(), name, group }, changed, config);
        worker.postgres = Some(self.clone());
        worker
    }

    fn leases(&self) -> &PgPool {
        self.0.leases.set_connect_options(named(&self.0.pool.connect_options()));
        &self.0.leases
    }

    fn hears(&self, queue: &str) -> bool { self.0.subscriptions.heard.borrow().contains(queue) }
}

// --- [REQUESTS]

fn named(options: &PgConnectOptions) -> PgConnectOptions { options.clone().application_name(options.get_application_name().unwrap_or(env!("CARGO_PKG_NAME"))) }

const fn is_unanswered(cause: &sqlx::Error) -> bool { matches!(cause, sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_)) }

async fn ask<T, E>(pool: &PgPool, limit: Duration, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, JobsError>
where JobsError: From<E> {
    let until = Instant::now() + limit;
    let asking = async {
        let connection = timeout_at(until, pool.acquire()).await.map_err(|_elapsed| sqlx::Error::PoolTimedOut).flatten()?;
        let mut connection = DropGuard::new(connection, |mut connection| connection.close_on_drop());
        let answer = timeout_at(until, question(&mut connection)).await.map_err(|elapsed| timed_out(elapsed).into()).and_then(|answer| Ok(answer?));
        let is_answered = !matches!(&answer, Err(JobsError::Store { cause, .. }) if is_unanswered(cause));
        is_answered.then(|| drop(DropGuard::dismiss(connection)));
        answer
    };
    asking.await.inspect_err(|error| tracing::warn!(error = %Report::new(error), "Job store request failed"))
}

async fn bounded<T, E: From<sqlx::Error>>(request: impl Future<Output = Result<T, E>>) -> Result<T, JobsError>
where JobsError: From<E> {
    Ok(timeout(REQUEST_LIMIT, request).await.map_err(|elapsed| E::from(timed_out(elapsed))).flatten()?)
}

fn timed_out(elapsed: Elapsed) -> sqlx::Error { sqlx::Error::Io(std::io::Error::new(ErrorKind::TimedOut, elapsed)) }

// --- [NOTIFICATIONS]

impl Subscriptions {
    fn subscribe(&self, queue: &str) -> watch::Receiver<()> {
        let mut changed = watch::Sender::default().subscribe();
        self.queues.send_modify(|queues| {
            queues.retain(|_, workers| !workers.is_closed());
            changed = queues.entry(queue.to_owned()).or_default().subscribe();
        });
        changed
    }

    fn interrupt(&self) {
        self.heard.send_replace(BTreeSet::new());
        self.queues.borrow().values().for_each(|workers| workers.send_replace(()));
    }

    async fn follow(&self, schema: &Schema) -> ! {
        let direct = self.direct.wait().await;
        let delays = || ExponentialBuilder::new().with_min_delay(RESPONSE_LIMIT).with_max_delay(REQUEST_LIMIT).with_jitter().without_max_times().build();
        let mut waits = delays();
        loop {
            let started = Instant::now();
            let Err(error) = self.listen(direct, schema).await;
            self.interrupt();
            tracing::warn!(error = %Report::new(&error), "PostgreSQL job notifications interrupted");
            (started.elapsed() > REQUEST_LIMIT).then(|| waits = delays());
            sleep(waits.next().unwrap_or(REQUEST_LIMIT)).await;
        }
    }

    async fn listen(&self, direct: &PgConnectOptions, schema: &Schema) -> Result<!, JobsError> {
        let mut listener = listener(direct).await?;
        let mut subscribed = self.queues.subscribe();
        let wake = |queue: &str| self.queues.borrow().get(queue).into_iter().for_each(|workers| workers.send_replace(()));
        loop {
            let names = subscribed.borrow_and_update().keys().cloned().collect::<BTreeSet<_>>();
            let added = names.difference(&self.heard.borrow()).cloned().map(Some).collect::<Vec<_>>();
            schema.listen(&mut listener, &added).await?;
            self.heard.send_replace(names);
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
    let dedicated = PgPoolOptions::new().max_connections(1).connect_lazy_with(named(options));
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
