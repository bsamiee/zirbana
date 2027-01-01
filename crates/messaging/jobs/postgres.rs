use core::{mem::DropGuard, time::Duration};
use std::io::{self, ErrorKind};
use std::sync::{Arc, OnceLock};
use std::{collections::BTreeMap, error::Report};

use backon::{BackoffBuilder, ConstantBuilder, ExponentialBuilder, Retryable};
use futures::future::{OptionFuture, join};
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::value::{self, StrDeserializer};
use sqlx::error::DatabaseError;
use sqlx::postgres::{PgConnectOptions, PgListener, PgNotification, PgPoolOptions};
use sqlx::{Acquire, Connection, PgConnection, PgPool};
use tokio::sync::{OnceCell, SetOnce, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;
use zirbana_postgres::errors::kind;

use self::{consumer::Consumer, schema::Schema};
use crate::configuration::WorkerConfig;
use crate::errors::{ErrorCode, JobsError};
use crate::{job::InitialPosition, worker::Worker};

// --- [MODULES] -------------------------------------------------------------------------

mod consumer;
pub mod homes;
#[cfg(feature = "opentelemetry")]
mod metrics;
pub mod moves;
mod queue;
mod relay;
pub mod restoration;
pub mod schema;
mod statistics;
mod streams;
mod transactions;

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_LIMIT: Duration = Duration::from_secs(30);
const RESPONSE_LIMIT: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const SILENCE_LIMIT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Postgres(Arc<Database>);

impl Postgres {
    pub const CONNECTIONS: u32 = 8;

    pub async fn open(direct: PgConnectOptions, pooled: PgConnectOptions) -> Result<Self, JobsError> {
        let pool = PgPoolOptions::new().max_connections(Self::CONNECTIONS / 2).connect_with(with_application_name(&pooled)).await?;
        Ok(Self::new(pool, Schema::default()).with_notifications(direct))
    }

    pub fn new(pool: PgPool, schema: Schema) -> Self {
        let leases = PgPoolOptions::new().max_connections(Self::CONNECTIONS / 2).test_before_acquire(false).before_acquire(|connection, used| {
            Box::pin(async move {
                let ping = OptionFuture::from((used.idle_for > RESPONSE_LIMIT).then(|| with_timeout(RESPONSE_LIMIT, connection.ping())));
                ping.await.transpose().map(|_| true)
            })
        });
        let leases = leases.connect_lazy_with(with_application_name(&pool.connect_options()));
        Self(Arc::new(Database { pool, leases, schema, subscriptions: Arc::default(), upkeep: OnceLock::new() }))
    }

    pub fn with_notifications(self, direct: PgConnectOptions) -> Self {
        drop(self.0.subscriptions.direct.set(direct));
        self
    }

    pub fn pool(&self) -> &PgPool { &self.0.pool }
    pub fn schema(&self) -> &Schema { &self.0.schema }

    pub fn queue(&self, name: String, config: WorkerConfig) -> Worker { self.worker(name, None, config) }
    pub fn stream(&self, name: String, group: String, from: InitialPosition, config: WorkerConfig) -> Worker { self.worker(name, Some((group, from)), config) }

    fn leases(&self) -> &PgPool {
        self.0.leases.set_connect_options(with_application_name(&self.0.pool.connect_options()));
        &self.0.leases
    }

    pub(crate) fn worker(&self, name: String, group: Option<(String, InitialPosition)>, config: WorkerConfig) -> Worker {
        let heard = self.subscribe(&name);
        Worker::spawn(Consumer { postgres: self.clone(), name, group, heard: heard.clone(), presence: OnceCell::new() }, heard, config)
    }

    fn subscribe(&self, queue: &str) -> watch::Receiver<bool> {
        self.0.upkeep.get_or_init(|| {
            let (pool, leases, schema, subscriptions) = (self.0.pool.clone(), self.0.leases.clone(), self.0.schema.clone(), Arc::clone(&self.0.subscriptions));
            AbortOnDropHandle::new(tokio::spawn(async move {
                let _closed = Box::pin(pool.close_event().do_until(join(schema.keep_maintained(&leases), subscriptions.follow(&schema)))).await;
                let closing = leases.close();
                subscriptions.wake(false, |_| true);
                closing.await;
            }))
        });
        self.0.subscriptions.subscribe(queue)
    }
}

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
    queues: watch::Sender<BTreeMap<String, watch::Sender<bool>>>,
}

impl Subscriptions {
    fn subscribe(&self, queue: &str) -> watch::Receiver<bool> {
        let mut heard = watch::Sender::default().subscribe();
        self.queues.send_if_modified(|queues| {
            queues.retain(|_, workers| !workers.is_closed());
            heard = queues.entry(queue.to_owned()).or_default().subscribe();
            !*heard.borrow()
        });
        heard
    }

    fn wake(&self, is_heard: bool, selects: impl Fn(&str) -> bool) { self.queues.borrow().iter().filter(|(queue, _)| selects(queue)).for_each(|(_, workers)| _ = workers.send_replace(is_heard)); }

    async fn follow(&self, schema: &Schema) -> ! {
        let direct = self.direct.wait().await;
        let interrupted = |error| {
            self.wake(false, |_| true);
            tracing::warn!(error = %Report::<JobsError>::new(error), "PostgreSQL job notifications interrupted");
        };
        Reconnection { refusal_limit: REQUEST_LIMIT, .. }.run(|| Box::pin(self.listen(direct, schema)), interrupted).await
    }

    async fn listen(&self, direct: &PgConnectOptions, schema: &Schema) -> Result<!, JobsError> {
        let mut listener = connect_listener(direct).await?;
        let mut subscribed = self.queues.subscribe();
        loop {
            let unheard = subscribed.borrow_and_update().iter().filter(|(_, workers)| !*workers.borrow()).map(|(queue, _)| Some(queue.clone())).collect::<Vec<_>>();
            subscribe_channels(schema, &mut listener, &unheard).await?;
            self.wake(true, |queue| unheard.iter().flatten().any(|added| added == queue));
            while let Some(notification) = tokio::select! {
                _ = subscribed.changed() => None,
                notification = receive_notification(&mut listener) => Some(notification?),
            } {
                self.wake(true, |queue| queue == notification.payload());
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Reconnection {
    pub outage_limit: Duration = REQUEST_LIMIT,
    pub refusal_limit: Duration = Duration::from_hours(1),
    pub wall_clock: fn() -> Timestamp = Timestamp::now,
}

impl Reconnection {
    pub async fn run<T, Connected: Future<Output = Result<T, JobsError>>>(self, connect: impl Fn() -> Connected, interrupted: impl Fn(JobsError)) -> T {
        let Self { outage_limit, refusal_limit, wall_clock } = self;
        let delays = |limit: Duration| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(limit / 2).with_jitter().without_max_times().build();
        let start = || [outage_limit, refusal_limit].map(delays);
        let [mut outages, mut refusals] = start();
        loop {
            let begun = Instant::now();
            let error = match connect().await {
                Ok(answer) => break answer,
                Err(error) => error,
            };
            if begun.elapsed() > outage_limit {
                [outages, refusals] = start();
            }
            let delay = if error.is_transient() { outages.next() } else { refusals.next() }.unwrap_or(refusal_limit);
            interrupted(error);
            let (until, due) = (Instant::now() + delay, wall_clock() + delay);
            while Instant::now() < until && wall_clock() < due {
                sleep_until(until.min(Instant::now() + SILENCE_LIMIT)).await;
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

macro_rules! ask {
    ($schema:expr, $executor:expr, $question:literal $(, $value:expr)* $(,)?) => {{
        let asked = sqlx::query_scalar($schema.sql(concat!("SELECT coalesce(to_json(", $question, "), 'null')")))$(.bind($value))*.fetch_one($executor).await;
        let sqlx::types::Json(answer) = asked.map_err($crate::errors::JobsError::from)?;
        answer
    }};
}

use ask;

fn with_application_name(options: &PgConnectOptions) -> PgConnectOptions { options.clone().application_name(options.get_application_name().unwrap_or(env!("CARGO_PKG_NAME"))) }

async fn with_connection<T, E>(pool: &PgPool, limit: Duration, question: impl AsyncFnOnce(&mut PgConnection) -> Result<T, E>) -> Result<T, JobsError>
where JobsError: From<E> {
    let until = Instant::now() + limit;
    let request = async {
        let connection = timeout_at(until, pool.acquire()).await.unwrap_or(Err(sqlx::Error::PoolTimedOut))?;
        let mut connection = DropGuard::new(connection, |cancelled| drop(cancelled.detach()));
        let answer = timeout_at(until, question(&mut connection)).await.map_err(|elapsed| sqlx::Error::from(io::Error::from(elapsed)))?;
        let _released = timeout_at(until.min(Instant::now() + RESPONSE_LIMIT), DropGuard::dismiss(connection).return_to_pool()).await;
        answer.map_err(JobsError::from)
    };
    request.await.inspect_err(|error| tracing::warn!(error = %Report::new(error), "Job store request failed"))
}

async fn retry_transient<T, Asked: Future<Output = Result<T, JobsError>>>(asking: impl FnMut() -> Asked) -> Result<T, JobsError> {
    Box::pin(with_request_timeout(asking.retry(ConstantBuilder::new().without_max_times()).when(JobsError::is_transient))).await
}

async fn with_request_timeout<T, E: From<sqlx::Error>>(request: impl Future<Output = Result<T, E>>) -> Result<T, JobsError>
where JobsError: From<E> {
    Ok(with_timeout(REQUEST_LIMIT, request).await?)
}

async fn with_timeout<T, E: From<sqlx::Error>>(limit: Duration, request: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    timeout(limit, request).await.unwrap_or_else(|elapsed| Err(sqlx::Error::from(io::Error::from(elapsed)).into()))
}

// --- [FAILURES]

impl From<&sqlx::Error> for ErrorCode {
    fn from(source: &sqlx::Error) -> Self {
        let state = source.as_database_error().and_then(DatabaseError::code);
        state.as_deref().and_then(|state| Self::deserialize(StrDeserializer::<value::Error>::new(state)).ok()).unwrap_or_else(|| match kind(source) {
            ErrorKind::HostUnreachable | ErrorKind::ResourceBusy | ErrorKind::StorageFull => Self::Unavailable,
            _ => Self::Refused,
        })
    }
}

impl From<sqlx::Error> for JobsError {
    fn from(cause: sqlx::Error) -> Self { Self::Store { code: ErrorCode::from(&cause), kind: kind(&cause), cause: Arc::new(cause) } }
}

// --- [NOTIFICATIONS]

async fn connect_listener(options: &PgConnectOptions) -> Result<PgListener, JobsError> {
    let dedicated = PgPoolOptions::new().max_connections(1).connect_lazy_with(with_application_name(options));
    let mut listener = with_request_timeout(PgListener::connect_with(&dedicated)).await?;
    listener.eager_reconnect(false);
    Ok(listener)
}

async fn subscribe_channels(schema: &Schema, listener: &mut PgListener, queues: &[Option<String>]) -> Result<(), JobsError> {
    let subscribing = async {
        let channels: Vec<String> = ask!(schema, &mut *listener, "array(SELECT jobs.channel(queue) FROM unnest($1::text[]) queue)", queues);
        Ok(listener.listen_all(channels.iter().map(String::as_str)).await?)
    };
    with_timeout(SILENCE_LIMIT, subscribing).await
}

async fn receive_notification(listener: &mut PgListener) -> Result<PgNotification, sqlx::Error> {
    loop {
        match timeout(SILENCE_LIMIT, listener.try_recv()).await {
            Ok(received) => break received?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into())),
            Err(_silent) => with_timeout(SILENCE_LIMIT, async { Acquire::acquire(&mut *listener).await?.ping().await }).await?,
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::queue::{ConflictResolution, ConflictingMessage, DeadLetterEvent, Queue, Stream};
pub use self::relay::{Login, OutboxRelay};
pub use self::statistics::{Backlog, GroupStatistics, OpenWork, OutboxStatistics, QueueStatistics, Statistics, StreamStatistics, Throughput, WorkerDrain, WorkerStatistics};
pub use self::streams::{Changes, Cursor, StreamPage, StreamRecord};
