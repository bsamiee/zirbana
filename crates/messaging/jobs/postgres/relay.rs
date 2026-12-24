use core::future::ready;
use core::mem;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt, OptionFuture, join, join_all};
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::error::DatabaseError;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{FromRow, PgPool};
use tokio::sync::watch;
use tokio::time::error::Elapsed;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use super::schema::Schema;
use super::{REQUEST_LIMIT, ask, bounded, received};
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const REFUSED_LIMIT: Duration = Duration::from_hours(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OutboxRelay {
    options: PgConnectOptions,
    schema: Schema,
    destinations: Vec<Destination>,
}

#[derive(Debug, Clone)]
struct Destination {
    options: PgConnectOptions,
    schema: Schema,
    queues: BTreeSet<String>,
}

#[derive(Debug)]
pub struct RelayGroup<Source: Ord> {
    relays: BTreeMap<Source, AbortOnDropHandle<!>>,
    failures: watch::Sender<BTreeMap<(Source, String), JobsError>>,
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

type Record<'group> = &'group (dyn Fn(&str, Option<JobsError>) + Send + Sync);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GROUP]

impl<Source: Ord> Default for RelayGroup<Source> {
    fn default() -> Self { Self { relays: BTreeMap::new(), failures: watch::Sender::default() } }
}

impl<Source: Clone + Ord + Send + Sync + 'static> RelayGroup<Source> {
    pub async fn start(&mut self, source: Source, relay: OutboxRelay) {
        self.stop(&source).await;
        let (failures, subject) = (self.failures.clone(), source.clone());
        let relaying = tokio::spawn(async move {
            let record = |database: &str, failure: Option<JobsError>| {
                let subject = (subject.clone(), database.to_owned());
                failures.send_modify(|held| {
                    drop(match failure {
                        Some(failure) => held.insert(subject, failure),
                        None => held.remove(&subject),
                    })
                });
            };
            relay.deliver(&record).await
        });
        self.relays.insert(source, AbortOnDropHandle::new(relaying));
    }

    pub async fn stop(&mut self, source: &Source) -> BTreeMap<(Source, String), JobsError> {
        OptionFuture::from(self.relays.remove(source).map(ended)).await;
        let mut unresolved = BTreeMap::new();
        self.failures.send_modify(|held| unresolved = held.extract_if(.., |(subject, _), _| subject == source).collect());
        unresolved
    }

    pub async fn close(mut self) -> BTreeMap<(Source, String), JobsError> {
        join_all(mem::take(&mut self.relays).into_values().map(ended)).await;
        self.failures.send_replace(BTreeMap::new())
    }

    #[must_use]
    pub fn failures(&self) -> watch::Receiver<BTreeMap<(Source, String), JobsError>> { self.failures.subscribe() }
}

async fn ended(relaying: AbortOnDropHandle<!>) {
    relaying.abort();
    drop(relaying.await);
}

// --- [SOURCE]

impl OutboxRelay {
    #[must_use]
    pub const fn new(options: PgConnectOptions, schema: Schema) -> Self { Self { options, schema, destinations: Vec::new() } }

    pub fn with_destination(mut self, options: PgConnectOptions, schema: Schema, queues: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, JobsError> {
        let queues = queues.into_iter().map(Into::into).collect::<BTreeSet<_>>();
        let assigned = self.destinations.iter().find_map(|held| held.queues.intersection(&queues).next());
        assigned.map_or(Ok(()), |queue| Err(JobsError::DuplicateDestination { queue: queue.clone() }))?;
        self.destinations.push(Destination { options, schema, queues });
        Ok(self)
    }

    pub async fn run(&self) -> ! { self.deliver(&|_, _| {}).await }

    async fn deliver(&self, record: Record<'_>) -> ! {
        let database = address(&self.options);
        retried(&database, record, || self.serve(record, &database).boxed()).await
    }

    async fn serve(&self, record: Record<'_>, database: &str) -> Result<!, JobsError> {
        let mut listener = bounded(PgListener::connect_with(&pool(&self.options, 1))).await?;
        listener.eager_reconnect(false);
        self.elect(&mut listener).await?;
        let channel = bounded(sqlx::query_scalar::<_, String>(self.schema.sql("SELECT jobs.channel(NULL)")).fetch_one(&mut listener)).await?;
        bounded(listener.listen(&channel)).await?;
        record(database, None);
        let source = pool(&self.options, self.destinations.len() + 1);
        let routes = self.destinations.iter().map(|destination| (address(&destination.options), destination, watch::Sender::<()>::default())).collect::<Vec<_>>();
        let deliveries = routes.iter().map(|(target, destination, sent)| retried(target, record, || self.follow(&source, destination, sent, || record(target, None)).boxed()).boxed());
        let waking = async {
            loop {
                match timeout(REQUEST_LIMIT, received(&mut listener)).await {
                    Ok(notified) => {
                        let queue = notified?;
                        routes.iter().filter(|(_, destination, _)| destination.queues.contains(queue.payload())).for_each(|(.., sent)| sent.send_modify(|()| {}));
                    }
                    Err(Elapsed { .. }) => _ = bounded(sqlx::query("SELECT").execute(&mut listener)).await?,
                }
            }
        };
        tokio::select! {
            interrupted = waking => interrupted,
            (never, _) = join(self.schema.keep_maintained(&source), join_all(deliveries)) => never,
        }
    }

    async fn elect(&self, listener: &mut PgListener) -> Result<(), JobsError> {
        loop {
            let elected = sqlx::query(self.schema.sql("SELECT set_config('lock_timeout', '20s', false), pg_advisory_lock(hashtextextended('jobs.relay', 0))"));
            match bounded(elected.execute(&mut *listener)).await {
                Err(JobsError::Store { source, .. }) if source.as_database_error().and_then(DatabaseError::code).as_deref() == Some("55P03") => {}
                settled => return settled.map(drop),
            }
        }
    }

    async fn follow(&self, source: &PgPool, Destination { options, schema, queues }: &Destination, sent: &watch::Sender<()>, connected: impl Fn() + Send) -> Result<!, JobsError> {
        let selected = queues.iter().map(String::as_str).collect::<Vec<_>>();
        let mut target = bounded(PgListener::connect_with(&pool(options, 1))).await?;
        target.eager_reconnect(false);
        let defined = bounded(sqlx::query_scalar::<_, String>(schema.sql("SELECT jobs.channel('')")).fetch_one(&mut target)).await?;
        bounded(target.listen(&defined)).await?;
        let mut sends = sent.subscribe();
        let local = async |receiver: &mut PgListener| {
            let stored = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.local_queues($1)")).bind(selected.as_slice());
            bounded(stored.fetch_one(receiver)).await
        };
        let mut held = local(&mut target).await?;
        let requeue = sqlx::query(self.schema.sql("SELECT jobs.requeue_after_restore($1::json, $2)")).bind(held.get()).bind(selected.as_slice());
        ask(source, REQUEST_LIMIT, async |connection| requeue.execute(connection).await).await?;
        connected();
        let mut upkeep = Instant::now();
        loop {
            let progressed = self.transfer(source, schema, &mut target, &held).await?;
            if Instant::now() >= upkeep {
                upkeep = Instant::now() + self.prune_receipts(source, schema, &mut target, &held).await?;
            }
            tokio::select! {
                biased;
                () = ready(()), if progressed => {}
                _ = timeout_at(upkeep, sends.changed()) => {}
                redefined = received(&mut target) => {
                    redefined?;
                    held = local(&mut target).await?;
                }
            }
        }
    }

    async fn transfer(&self, source: &PgPool, schema: &Schema, target: &mut PgListener, local: &RawValue) -> Result<bool, JobsError> {
        let read = sqlx::query_scalar::<_, Option<Box<RawValue>>>(
            self.schema.sql("WITH batch AS MATERIALIZED (SELECT jobs.read_outbox($1::json) AS message) SELECT CASE WHEN json_array_length(message->'rows') > 0 THEN message END FROM batch"),
        );
        let read = read.bind(local.get());
        let Some(batch) = ask(source, REQUEST_LIMIT, async |connection| read.fetch_one(connection).await).await? else { return Ok(false) };
        let accept = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.accept_messages($1::json)")).bind(batch.get());
        let receipts = bounded(accept.fetch_one(target)).await?;
        let acknowledge = sqlx::query_as::<_, (i64, i64)>(self.schema.sql("SELECT delivered, conflicts FROM jobs.acknowledge($1::json)")).bind(receipts.get());
        let (delivered, conflicts) = ask(source, REQUEST_LIMIT, async |connection| acknowledge.fetch_one(connection).await).await?;
        (conflicts > 0).then(|| tracing::error!(database = self.options.get_database(), conflicts, "Outbox messages conflict with earlier receipts"));
        Ok(delivered + conflicts > 0)
    }

    async fn prune_receipts(&self, source: &PgPool, schema: &Schema, target: &mut PgListener, local: &RawValue) -> Result<Duration, JobsError> {
        let relayed = sqlx::query_as::<_, (Uuid, Box<RawValue>)>(self.schema.sql("SELECT origin, jobs.relayed_positions($1::json) FROM jobs.installation"));
        let relayed = relayed.bind(local.get());
        let (origin, relayed) = ask(source, REQUEST_LIMIT, async |connection| relayed.fetch_one(connection).await).await?;
        let delete = sqlx::query_scalar::<_, i32>(schema.sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get());
        match bounded(delete.fetch_one(target)).await? {
            0 => {
                let pruned = sqlx::query(self.schema.sql("SELECT jobs.receipts_pruned($1::json)")).bind(relayed.get());
                ask(source, REQUEST_LIMIT, async |connection| pruned.execute(connection).await).await?;
                Ok(REQUEST_LIMIT)
            }
            _ => Ok(RETRY_INTERVAL),
        }
    }
}

fn address(options: &PgConnectOptions) -> String { format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or_default()) }

fn pool(options: &PgConnectOptions, connections: usize) -> PgPool {
    PgPoolOptions::new().max_connections(u32::try_from(connections).unwrap_or(u32::MAX)).acquire_timeout(REQUEST_LIMIT).connect_lazy_with(options.clone())
}

async fn retried<'attempt>(database: &str, record: Record<'_>, attempt: impl Fn() -> BoxFuture<'attempt, Result<!, JobsError>>) -> ! {
    let delays = |most| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(most).with_jitter().without_max_times().build();
    let mut waits = delays(REFUSED_LIMIT);
    loop {
        let started = Instant::now();
        let Err(error) = attempt().await;
        (started.elapsed() > REQUEST_LIMIT).then(|| waits = delays(REFUSED_LIMIT));
        let wait = waits.next().unwrap_or(REFUSED_LIMIT).min(if error.is_transient() { REQUEST_LIMIT } else { REFUSED_LIMIT });
        tracing::warn!(database, %error, ?wait, "Outbox relay interrupted");
        record(database, Some(error));
        sleep(wait).await;
    }
}
