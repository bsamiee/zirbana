use core::time::Duration;
use std::collections::BTreeSet;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{AssertSqlSafe, FromRow, PgPool};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::schema::Schema;
use super::{REQUEST_LIMIT, bounded, received};
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const RETRY_INTERVAL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OutboxRelay {
    options: PgConnectOptions,
    schema: Schema,
}

#[derive(Debug, Clone)]
pub struct RelayDestination {
    relay: OutboxRelay,
    queues: BTreeSet<String>,
}

struct Destination<'target> {
    target: &'target RelayDestination,
    changed: watch::Sender<()>,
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

    #[must_use]
    pub fn destination(self, queues: impl IntoIterator<Item = impl Into<String>>) -> RelayDestination {
        RelayDestination { relay: self, queues: queues.into_iter().map(Into::into).collect() }
    }

    pub async fn run(&self, targets: &[RelayDestination], shutdown: CancellationToken) -> Result<(), JobsError> {
        {
            let mut assigned = BTreeSet::new();
            if let Some(queue) = targets.iter().flat_map(|target| &target.queues).find(|&queue| !assigned.insert(queue)) {
                return Err(JobsError::DuplicateDestination { queue: queue.clone() });
            }
        }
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

    async fn serve(&self, targets: &[RelayDestination]) -> Result<(), JobsError> {
        let mut listener = bounded(PgListener::connect_with(&self.pool(1))).await?;
        listener.eager_reconnect(false);
        let elect = sqlx::query_as::<_, (bool, String)>(self.schema.sql("SELECT pg_try_advisory_lock(hashtextextended('jobs.relay', 0)), jobs.channel(NULL)"));
        let (elected, channel) = bounded(elect.fetch_one(&mut listener)).await?;
        if !elected {
            return Ok(());
        }
        bounded(listener.listen(&channel)).await?;
        let destinations = targets.iter().filter(|target| !target.queues.is_empty()).map(|target| Destination { target, changed: watch::Sender::default() }).collect::<Vec<_>>();
        let source = self.pool(destinations.len().max(1));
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
            while let Ok(sent) = timeout_at(until, received(&mut *listener)).await {
                let sent = sent?;
                if sent.payload().is_empty() {
                    break;
                }
                destinations.iter().filter(|destination| destination.target.queues.contains(sent.payload())).for_each(|destination| destination.changed.send_modify(|()| {}));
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
        let (database, target) = (self.options.get_database(), destination.target.relay.options.get_database());
        let mut delays = backoff();
        loop {
            let started = Instant::now();
            let Err(error) = self.follow(source, destination).await;
            if error.is_transient() {
                tracing::warn!(database, target, %error, "Outbox delivery interrupted, retrying");
            } else {
                tracing::error!(database, target, %error, "Outbox cannot be delivered");
            }
            (started.elapsed() > REQUEST_LIMIT).then(|| delays = backoff());
            sleep(delays.next().unwrap_or(REQUEST_LIMIT)).await;
        }
    }

    async fn follow(&self, source: &PgPool, Destination { target, changed }: &Destination<'_>) -> Result<!, JobsError> {
        let schema = &target.relay.schema;
        let selected = target.queues.iter().map(String::as_str).collect::<Vec<_>>();
        let mut target = bounded(PgListener::connect_with(&target.relay.pool(1))).await?;
        target.eager_reconnect(false);
        let defined = bounded(sqlx::query_scalar::<_, String>(schema.sql("SELECT jobs.channel('')")).fetch_one(&mut target)).await?;
        bounded(target.listen(&defined)).await?;
        let mut sends = changed.subscribe();
        let mut upkeep = Instant::now();
        loop {
            let local = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql(
                "WITH observed AS MATERIALIZED (SELECT jobs.local_queues() AS state)
                 SELECT json_build_object(
                         'queues', ARRAY(SELECT name FROM json_array_elements_text(observed.state->'queues') AS candidate(name)
                                         WHERE name = ANY($1::text[])),
                         'positions', observed.state->'positions')
                 FROM observed",
            ));
            let local = bounded(local.bind(selected.as_slice()).fetch_one(&mut target)).await?;
            if Instant::now() >= upkeep {
                let relayed = sqlx::query_as::<_, (Uuid, Box<RawValue>)>(self.schema.sql("SELECT origin, jobs.relayed_positions($1::json) FROM jobs.installation"));
                let (origin, relayed) = bounded(relayed.bind(local.get()).fetch_one(source)).await?;
                let delete = sqlx::query_scalar::<_, i32>(schema.sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get());
                let deleted = bounded(delete.fetch_one(&mut target)).await?;
                if deleted == 0 {
                    bounded(sqlx::query(self.schema.sql("SELECT jobs.receipts_pruned($1::json)")).bind(relayed.get()).execute(source)).await?;
                }
                upkeep = Instant::now() + if deleted > 0 { RETRY_INTERVAL } else { REQUEST_LIMIT };
            }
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
            tokio::select! {
                _ = timeout_at(upkeep, sends.changed()) => {}
                redefined = received(&mut target) => drop(redefined?),
            }
        }
    }
}

fn backoff() -> ExponentialBackoff { ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(REQUEST_LIMIT).with_jitter().without_max_times().build() }
