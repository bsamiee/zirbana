use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::future::{OptionFuture, join_all};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::error::DatabaseError;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{ConnectOptions, FromRow, PgConnection};
use tokio::sync::watch;
use tokio::time::error::Elapsed;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use super::schema::Schema;
use super::{REQUEST_LIMIT, bounded, listener, named, received};
use crate::errors::{ErrorCode, JobsError};

// --- [VALUES] --------------------------------------------------------------------------

const RETRY_INTERVAL: Duration = Duration::from_secs(1);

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
    pub refusal: Option<String>,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

#[derive(Debug)]
enum Interruption {
    Source(JobsError),
    Destination(JobsError),
}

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
                failures.send_if_modified(|held| match failure {
                    Some(failure) => {
                        held.insert(subject, failure);
                        true
                    }
                    None => held.remove(&subject).is_some(),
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

    pub async fn close(self) -> BTreeMap<(Source, String), JobsError> {
        join_all(self.relays.into_values().map(ended)).await;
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

    #[must_use]
    pub const fn connections(transfers: usize) -> u64 { 2 + transfers as u64 }

    pub async fn run(&self) -> ! { self.deliver(&|_: &str, _| {}).await }

    async fn deliver(&self, record: &impl Fn(&str, Option<JobsError>)) -> ! {
        let (database, mut delays) = (address(&self.options), delays());
        loop {
            let mut connected = None;
            let Err(error) = Box::pin(self.serve(&database, record, &mut connected)).await;
            interrupted(&mut delays, &database, record, connected, error).await;
        }
    }

    async fn serve(&self, database: &str, record: &impl Fn(&str, Option<JobsError>), connected: &mut Option<Instant>) -> Result<!, JobsError> {
        let mut listener = listener(&self.options).await?;
        self.elect(&mut listener, || record(database, None)).await?;
        self.schema.listen(&mut listener, &[None]).await?;
        record(database, None);
        *connected = Some(Instant::now());
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(named(&self.options));
        let routes = self.destinations.iter().map(|destination| (destination, watch::Sender::<()>::default())).collect::<Vec<_>>();
        let mut deliveries = routes.iter().map(|(destination, sent)| self.supply(destination, sent, record)).collect::<FuturesUnordered<_>>();
        let waking = async {
            loop {
                match timeout(REQUEST_LIMIT, received(&mut listener)).await {
                    Ok(notified) => {
                        let queue = notified?;
                        routes.iter().filter(|(destination, _)| destination.queues.contains(queue.payload())).for_each(|(_, sent)| sent.send_replace(()));
                    }
                    Err(Elapsed { .. }) => _ = bounded(sqlx::query("SELECT").execute(&mut listener)).await?,
                }
            }
        };
        tokio::select! {
            interrupted = waking => interrupted,
            Some(interrupted) = deliveries.next() => interrupted,
            never = self.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn elect(&self, listener: &mut PgListener, waiting: impl Fn()) -> Result<(), JobsError> {
        loop {
            let elected = sqlx::query(self.schema.sql("SELECT set_config('lock_timeout', '20s', false), pg_advisory_lock(hashtextextended('jobs.relay', 0))"));
            match bounded(elected.execute(&mut *listener)).await {
                Err(JobsError::Store { cause, .. }) if cause.as_database_error().and_then(DatabaseError::code).as_deref() == Some("55P03") => waiting(),
                settled => return settled.map(drop),
            }
        }
    }

    // --- [DESTINATION]

    async fn supply(&self, destination: &Destination, sent: &watch::Sender<()>, record: &impl Fn(&str, Option<JobsError>)) -> Result<!, JobsError> {
        let (database, mut delays) = (address(&destination.options), delays());
        loop {
            let mut connected = None;
            match self.transfer(destination, &database, sent.subscribe(), record, &mut connected).await {
                Ok(()) => {}
                Err(Interruption::Source(error)) => return Err(error),
                Err(Interruption::Destination(error)) => interrupted(&mut delays, &database, record, connected, error).await,
            }
        }
    }

    async fn transfer(
        &self,
        Destination { options, schema, queues }: &Destination,
        database: &str,
        mut sends: watch::Receiver<()>,
        record: &impl Fn(&str, Option<JobsError>),
        connected: &mut Option<Instant>,
    ) -> Result<(), Interruption> {
        let selected = queues.iter().map(String::as_str).collect::<Vec<_>>();
        let mut target = listener(options).await.map_err(Interruption::Destination)?;
        schema.listen(&mut target, &[Some(String::new())]).await.map_err(Interruption::Destination)?;
        let stored = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.local_queues($1)")).bind(selected.as_slice());
        let local = bounded(stored.fetch_one(&mut target)).await.map_err(Interruption::Destination)?;
        let found = sqlx::query(schema.sql("SELECT count(jobs.find_queue(name)) FROM unnest($1::text[]) name")).bind(selected.as_slice());
        let absent = match bounded(found.execute(&mut target)).await {
            Err(error) if error.code() == Some(ErrorCode::UnknownQueue) => {
                tracing::warn!(database, error = %Report::new(&error), "Outbox messages wait for their queue");
                Some(error)
            }
            found => found.map(|_| None).map_err(Interruption::Destination)?,
        };
        let mut source = bounded(named(&self.options).connect()).await.map_err(Interruption::Source)?;
        let requeued = sqlx::query(self.schema.sql("SELECT jobs.requeue_after_restore($1::json, $2)")).bind(local.get()).bind(selected.as_slice());
        bounded(requeued.execute(&mut source)).await.map_err(Interruption::Source)?;
        record(database, absent);
        *connected = Some(Instant::now());
        let (mut upkeep, mut answers) = (Instant::now(), None::<String>);
        loop {
            let settling = sqlx::query_as::<_, (Vec<String>, Option<Box<RawValue>>)>(
                self.schema.sql("SELECT conflicts, (SELECT batch FROM jobs.read_outbox($1::json) batch WHERE batch->'rows'->0 IS NOT NULL) FROM jobs.acknowledge($2::json)"),
            );
            let (conflicts, batch) = bounded(settling.bind(local.get()).bind(answers.take()).fetch_one(&mut source)).await.map_err(Interruption::Source)?;
            (!conflicts.is_empty()).then(|| tracing::error!(database = address(&self.options), ?conflicts, "Outbox messages conflict with earlier receipts or were refused"));
            let idle = match batch {
                None => REQUEST_LIMIT,
                Some(batch) => {
                    let accept = sqlx::query_scalar(schema.sql("SELECT nullif(jobs.accept_messages($1::json)::text, '[]')")).bind(batch.get());
                    answers = bounded(accept.fetch_one(&mut target)).await.map_err(Interruption::Destination)?;
                    answers.as_ref().map_or(RETRY_INTERVAL, |_| Duration::ZERO)
                }
            };
            if Instant::now() >= upkeep {
                upkeep = Instant::now() + self.prune_receipts(schema, &local, &mut source, &mut target).await?;
            }
            tokio::select! {
                _ = timeout_at(upkeep.min(Instant::now() + idle), sends.changed()) => {}
                redefined = received(&mut target) => return redefined.map(drop).map_err(|error| Interruption::Destination(error.into())),
            }
        }
    }

    async fn prune_receipts(&self, schema: &Schema, local: &RawValue, source: &mut PgConnection, target: &mut PgListener) -> Result<Duration, Interruption> {
        let relayed = sqlx::query_as::<_, (Uuid, Box<RawValue>)>(self.schema.sql("SELECT origin, jobs.relayed_positions($1::json) FROM jobs.installation")).bind(local.get());
        let (origin, relayed) = bounded(relayed.fetch_one(&mut *source)).await.map_err(Interruption::Source)?;
        let delete = sqlx::query_scalar::<_, i32>(schema.sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get());
        match bounded(delete.fetch_one(target)).await.map_err(Interruption::Destination)? {
            0 => {
                let pruned = sqlx::query(self.schema.sql("SELECT jobs.receipts_pruned($1::json)")).bind(relayed.get());
                bounded(pruned.execute(source)).await.map_err(Interruption::Source)?;
                Ok(REQUEST_LIMIT)
            }
            _ => Ok(Duration::ZERO),
        }
    }
}

// --- [RECOVERY]

fn address(options: &PgConnectOptions) -> String { format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username())) }

fn delays() -> [ExponentialBackoff; 2] {
    [REQUEST_LIMIT, Duration::from_hours(1)].map(|most| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(most / 2).with_jitter().without_max_times().build())
}

async fn interrupted(held: &mut [ExponentialBackoff; 2], database: &str, record: &impl Fn(&str, Option<JobsError>), connected: Option<Instant>, error: JobsError) {
    connected.is_some_and(|since| since.elapsed() > REQUEST_LIMIT).then(|| *held = delays());
    let [transient, refused] = held;
    let wait = if error.is_transient() {
        tracing::warn!(database, error = %Report::new(&error), "Outbox relay interrupted");
        transient.next()
    } else {
        tracing::error!(database, error = %Report::new(&error), "Outbox relay refused");
        refused.next()
    };
    record(database, Some(error));
    sleep(wait.unwrap_or(REQUEST_LIMIT)).await;
}
