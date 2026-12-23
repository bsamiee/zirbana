use core::convert::identity;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{AssertSqlSafe, FromRow, PgPool};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::schema::Schema;
use super::timed_out;
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_LIMIT: Duration = Duration::from_secs(30);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OutboxRelay {
    options: PgConnectOptions,
    schema: Schema,
}

struct Destination<'target> {
    target: &'target OutboxRelay,
    queues: watch::Sender<BTreeSet<String>>,
}

#[derive(Debug, FromRow)]
pub struct ConflictingMessage {
    pub id: Uuid,
    pub queue: String,
    pub signal: Option<String>,
    pub key: Option<String>,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub sent_at: Timestamp,
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub conflicted_at: Timestamp,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OutboxRelay {
    #[must_use]
    pub const fn new(options: PgConnectOptions, schema: Schema) -> Self { Self { options, schema } }

    pub async fn run(&self, targets: &[Self], shutdown: CancellationToken) -> Result<(), JobsError> {
        let mut delays = backoff();
        let serving = async {
            loop {
                let started = Instant::now();
                match self.serve(targets).await {
                    Ok(()) => sleep(RETRY_INTERVAL).await,
                    Err(error) if error.is_transient() => {
                        tracing::warn!(database = self.options.get_database(), %error, "Outbox relay interrupted, retrying");
                        (started.elapsed() > REQUEST_LIMIT).then(|| delays = backoff());
                        sleep(delays.next().unwrap_or(REQUEST_LIMIT)).await;
                    }
                    Err(error) => break error,
                }
            }
        };
        shutdown.run_until_cancelled(serving).await.map_or(Ok(()), Err)
    }

    fn pool(&self, connections: usize) -> PgPool {
        let connections = u32::try_from(connections).unwrap_or(u32::MAX);
        PgPoolOptions::new().max_connections(connections).acquire_timeout(REQUEST_LIMIT).connect_lazy_with(self.options.clone())
    }

    async fn serve(&self, targets: &[Self]) -> Result<(), JobsError> {
        let mut listener = bounded(PgListener::connect_with(&self.pool(1))).await?;
        listener.eager_reconnect(false);
        let elect = sqlx::query_as::<_, (bool, String)>(self.schema.sql("SELECT pg_try_advisory_lock(hashtextextended('jobs.relay', 0)), jobs.channel(NULL)"));
        let (elected, channel) = bounded(elect.fetch_one(&mut listener)).await?;
        if !elected {
            return Ok(());
        }
        bounded(listener.listen(&channel)).await?;
        let source = self.pool(targets.len().max(1));
        let destinations = targets.iter().map(|target| Destination { target, queues: watch::Sender::default() }).collect::<Vec<_>>();
        let mut tasks = FuturesUnordered::<BoxFuture<'_, Result<!, JobsError>>>::new();
        tasks.push(self.advance(&mut listener, &destinations).boxed());
        tasks.push(self.drop_partitions().boxed());
        tasks.extend(destinations.iter().map(|destination| self.deliver(&source, destination).map(Ok).boxed()));
        match tasks.next().await {
            Some(Err(error)) => Err(error),
            None => Ok(()),
        }
    }

    // --- [SOURCE]

    async fn advance(&self, listener: &mut PgListener, destinations: &[Destination<'_>]) -> Result<!, JobsError> {
        let mut upkeep = Instant::now();
        loop {
            let state = sqlx::query_as::<_, (bool, bool, Vec<String>)>(self.schema.sql(
                "SELECT jobs.advance_visibility_floor(), EXISTS (SELECT FROM jobs.job WHERE state = 'waiting'),
                        ARRAY(SELECT s.name FROM jobs.stream s WHERE EXISTS (SELECT FROM jobs.stream_buffer b WHERE b.stream = s.name) ORDER BY s.name)",
            ));
            let (_, waiting, streams) = bounded(state.fetch_one(&mut *listener)).await?;
            if Instant::now() >= upkeep {
                bounded(sqlx::query(self.schema.sql("SELECT jobs.delete_expired()")).execute(&mut *listener)).await?;
                upkeep = Instant::now() + REQUEST_LIMIT;
            }
            let mut appended = 0;
            for name in streams {
                appended += bounded(sqlx::query_scalar::<_, i32>(self.schema.sql("SELECT jobs.append_records($1)")).bind(name).fetch_one(&mut *listener)).await?;
            }
            let until = match (appended, waiting) {
                (1.., _) => Instant::now(),
                (_, true) => Instant::now() + RETRY_INTERVAL,
                (_, false) => upkeep,
            };
            while let Ok(received) = timeout_at(until, listener.try_recv()).await {
                let sent = received?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into()))?;
                if sent.payload().is_empty() {
                    break;
                }
                let holds = |destination: &&Destination<'_>| destination.queues.borrow().contains(sent.payload());
                let is_known = destinations.iter().any(|destination| holds(&destination));
                destinations.iter().filter(|destination| !is_known || holds(destination)).for_each(|destination| destination.queues.send_modify(|_| {}));
            }
        }
    }

    async fn drop_partitions(&self) -> Result<!, JobsError> {
        let pool = self.pool(1);
        loop {
            let expired = sqlx::query_as::<_, (String, i64, Option<String>)>(self.schema.sql("SELECT stream, first_position, detach FROM jobs.expired_partitions()"));
            for (stream, position, detach) in bounded(expired.fetch_all(&pool)).await? {
                if let Some(statement) = detach {
                    bounded(sqlx::raw_sql(AssertSqlSafe(statement)).execute(&pool)).await?;
                }
                bounded(sqlx::query(self.schema.sql("SELECT jobs.drop_partition($1, $2)")).bind(stream).bind(position).execute(&pool)).await?;
            }
            sleep(REQUEST_LIMIT).await;
        }
    }

    // --- [DESTINATIONS]

    async fn deliver(&self, source: &PgPool, destination: &Destination<'_>) -> ! {
        let (database, target) = (self.options.get_database(), destination.target.options.get_database());
        let pool = destination.target.pool(1);
        let mut delays = backoff();
        loop {
            let started = Instant::now();
            let Err(error) = self.follow(source, &pool, destination).await;
            if error.is_transient() {
                tracing::warn!(database, target, %error, "Outbox delivery interrupted, retrying");
            } else {
                tracing::error!(database, target, %error, "Outbox cannot be delivered");
            }
            (started.elapsed() > REQUEST_LIMIT).then(|| delays = backoff());
            sleep(delays.next().unwrap_or(REQUEST_LIMIT)).await;
        }
    }

    async fn follow(&self, source: &PgPool, pool: &PgPool, Destination { target: Self { schema, .. }, queues }: &Destination<'_>) -> Result<!, JobsError> {
        let mut target = bounded(PgListener::connect_with(pool)).await?;
        target.eager_reconnect(false);
        let defined = bounded(sqlx::query_scalar::<_, String>(schema.sql("SELECT jobs.channel('')")).fetch_one(&mut target)).await?;
        bounded(target.listen(&defined)).await?;
        let mut sends = queues.subscribe();
        let mut upkeep = Instant::now();
        loop {
            let local = sqlx::query_as::<_, (Box<RawValue>, Vec<String>)>(schema.sql("SELECT jobs.local_queues(), ARRAY(SELECT name FROM jobs.queue WHERE remote_app IS NULL)"));
            let (local, names) = bounded(local.fetch_one(&mut target)).await?;
            queues.send_if_modified(|known| {
                *known = names.into_iter().collect();
                false
            });
            let read = sqlx::query_as::<_, (Box<RawValue>, bool, bool)>(self.schema.sql(
                "WITH batch AS MATERIALIZED (SELECT jobs.read_outbox($1::json) AS message)
                 SELECT message, coalesce((message->>'regressed')::boolean, false), json_array_length(message->'rows') > 0 FROM batch",
            ));
            let (batch, is_regressed, is_occupied) = bounded(read.bind(local.get()).fetch_one(source)).await?;
            if is_regressed {
                bounded(sqlx::query(self.schema.sql("SELECT jobs.requeue_after_restore($1::json)")).bind(local.get()).execute(source)).await?;
                continue;
            }
            if is_occupied {
                let accept = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.accept_messages($1::json)")).bind(batch.get());
                let receipts = bounded(accept.fetch_one(&mut target)).await?;
                let acknowledge = sqlx::query_as::<_, (i64, i64)>(self.schema.sql("SELECT delivered, conflicts FROM jobs.acknowledge($1::json)")).bind(receipts.get());
                let (delivered, conflicts) = bounded(acknowledge.fetch_one(source)).await?;
                (conflicts > 0).then(|| tracing::error!(database = self.options.get_database(), conflicts, "Outbox messages conflict with earlier receipts"));
                if delivered + conflicts > 0 {
                    continue;
                }
            }
            if Instant::now() >= upkeep {
                let relayed = sqlx::query_as::<_, (Uuid, Box<RawValue>)>(self.schema.sql("SELECT origin, jobs.relayed_positions() FROM jobs.installation"));
                let (origin, relayed) = bounded(relayed.fetch_one(source)).await?;
                let delete = sqlx::query_scalar::<_, i32>(schema.sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get());
                let deleted = bounded(delete.fetch_one(&mut target)).await?;
                upkeep = Instant::now() + if deleted > 0 { RETRY_INTERVAL } else { REQUEST_LIMIT };
            }
            tokio::select! {
                _ = timeout_at(upkeep, sends.changed()) => {}
                redefined = target.try_recv() => drop(redefined?.ok_or_else(|| sqlx::Error::Io(ErrorKind::ConnectionAborted.into()))?),
            }
        }
    }
}

fn backoff() -> ExponentialBackoff { ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(REQUEST_LIMIT).with_jitter().without_max_times().build() }

async fn bounded<T>(request: impl Future<Output = Result<T, sqlx::Error>>) -> Result<T, JobsError> { Ok(timeout(REQUEST_LIMIT, request).await.map_err(timed_out).and_then(identity)?) }
