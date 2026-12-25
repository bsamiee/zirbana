use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Arc, OnceLock};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{BoxFuture, FutureExt, OptionFuture, TryFutureExt, join, join_all};
use jiff::Timestamp;
use serde::Deserialize;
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
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictResolution {
    Requeue,
    Discard,
}

type Record<'group> = &'group (dyn Fn(&str, Option<JobsError>) + Send + Sync);

#[derive(Debug)]
struct Route<'relay> {
    source: &'relay str,
    target: String,
    destination: &'relay Destination,
    sent: watch::Sender<()>,
}

#[derive(Debug)]
struct Interruption<'relay> {
    database: &'relay str,
    error: JobsError,
}

#[derive(Debug, Deserialize)]
struct Batch<'reply> {
    is_partial: bool,
    #[serde(borrow)]
    rows: Vec<&'reply RawValue>,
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

    pub async fn run(&self) -> ! { self.deliver(&|_, _| {}).await }

    async fn deliver(&self, record: Record<'_>) -> ! {
        let database = address(&self.options);
        retried(record, |connected| self.serve(record, &database, connected).map_err(at(&database)).boxed()).await
    }

    async fn serve(&self, record: Record<'_>, database: &str, connected: Arc<OnceLock<Instant>>) -> Result<!, JobsError> {
        let mut listener = listener(&self.options).await?;
        self.elect(&mut listener, || record(database, None)).await?;
        self.schema.listen(&mut listener, &[None]).await?;
        record(database, None);
        connected.get_or_init(Instant::now);
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(named(&self.options));
        let routes = self.destinations.iter().map(|destination| Route { source: database, target: address(&destination.options), destination, sent: watch::Sender::default() }).collect::<Vec<_>>();
        let deliveries = routes.iter().map(|route| retried(record, |since| self.follow(route, record, since).boxed()).boxed());
        let waking = async {
            loop {
                match timeout(REQUEST_LIMIT, received(&mut listener)).await {
                    Ok(notified) => {
                        let queue = notified?;
                        routes.iter().filter(|route| route.destination.queues.contains(queue.payload())).for_each(|route| route.sent.send_replace(()));
                    }
                    Err(Elapsed { .. }) => _ = bounded(sqlx::query("SELECT").execute(&mut listener)).await?,
                }
            }
        };
        tokio::select! {
            interrupted = waking => interrupted,
            (never, _) = join(self.schema.keep_maintained(&maintained), join_all(deliveries)) => never,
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

    async fn follow<'route>(&self, route: &'route Route<'_>, record: Record<'_>, connected: Arc<OnceLock<Instant>>) -> Result<!, Interruption<'route>> {
        let Destination { options, schema, queues } = route.destination;
        let selected = queues.iter().map(String::as_str).collect::<Vec<_>>();
        let origin = named(&self.options);
        let (opened, heard) = join(bounded(origin.connect()).map_err(at(route.source)), listener(options).map_err(at(&route.target))).await;
        let (mut source, mut target) = (opened?, heard?);
        schema.listen(&mut target, &[Some(String::new())]).await.map_err(at(&route.target))?;
        let mut sends = route.sent.subscribe();
        let mut upkeep = Instant::now();
        loop {
            let stored = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.local_queues($1)")).bind(selected.as_slice());
            let local = bounded(stored.fetch_one(&mut target)).await.map_err(at(&route.target))?;
            let found = sqlx::query(schema.sql("SELECT count(jobs.find_queue(name)) FROM unnest($1::text[]) name")).bind(selected.as_slice());
            let absent = match bounded(found.execute(&mut target)).await {
                Err(error) if error.code() == Some(ErrorCode::UnknownQueue) => {
                    tracing::warn!(database = route.target, error = %Report::new(&error), "Outbox messages wait for their queue");
                    Some(error)
                }
                found => found.map(|_| None).map_err(at(&route.target))?,
            };
            let requeued = sqlx::query(self.schema.sql("SELECT jobs.requeue_after_restore($1::json, $2)")).bind(local.get()).bind(selected.as_slice());
            bounded(requeued.execute(&mut source)).await.map_err(at(route.source))?;
            record(route.source, None);
            record(&route.target, absent);
            connected.get_or_init(Instant::now);
            loop {
                let pause = self.transfer(route, &local, &mut source, &mut target).await?;
                if Instant::now() >= upkeep {
                    upkeep = Instant::now() + self.prune_receipts(route, &local, &mut source, &mut target).await?;
                }
                let next = pause.map_or(upkeep, |pause| upkeep.min(Instant::now() + pause));
                tokio::select! {
                    _ = timeout_at(next, sends.changed()) => {}
                    redefined = received(&mut target) => {
                        redefined.map_err(JobsError::from).map_err(at(&route.target))?;
                        break;
                    }
                }
            }
        }
    }

    async fn transfer<'route>(&self, route: &'route Route<'_>, local: &RawValue, source: &mut PgConnection, target: &mut PgListener) -> Result<Option<Duration>, Interruption<'route>> {
        let read = sqlx::query_scalar::<_, Box<RawValue>>(self.schema.sql("SELECT jobs.read_outbox($1::json)")).bind(local.get());
        let batch = bounded(read.fetch_one(&mut *source)).await.map_err(at(route.source))?;
        let Batch { is_partial, rows } = serde_path_to_error::deserialize(&*batch).map_err(JobsError::from).map_err(at(route.source))?;
        match rows.len() {
            0 => Ok(None),
            sent => {
                let accept = sqlx::query_scalar::<_, Box<RawValue>>(route.destination.schema.sql("SELECT jobs.accept_messages($1::json)")).bind(batch.get());
                let answers = bounded(accept.fetch_one(target)).await.map_err(at(&route.target))?;
                let acknowledge = sqlx::query_as::<_, (i64, Vec<String>)>(self.schema.sql("SELECT settled, conflicts FROM jobs.acknowledge($1::json)")).bind(answers.get());
                let (settled, conflicts) = bounded(acknowledge.fetch_one(source)).await.map_err(at(route.source))?;
                (!conflicts.is_empty()).then(|| tracing::error!(database = route.source, queues = ?conflicts, "Outbox messages conflict with earlier receipts"));
                Ok(match usize::try_from(settled).unwrap_or_default() {
                    0 => Some(RETRY_INTERVAL),
                    settled => (is_partial || settled < sent).then_some(Duration::ZERO),
                })
            }
        }
    }

    async fn prune_receipts<'route>(&self, route: &'route Route<'_>, local: &RawValue, source: &mut PgConnection, target: &mut PgListener) -> Result<Duration, Interruption<'route>> {
        let relayed = sqlx::query_as::<_, (Uuid, Box<RawValue>)>(self.schema.sql("SELECT origin, jobs.relayed_positions($1::json) FROM jobs.installation")).bind(local.get());
        let (origin, relayed) = bounded(relayed.fetch_one(&mut *source)).await.map_err(at(route.source))?;
        let delete = sqlx::query_scalar::<_, i32>(route.destination.schema.sql("SELECT jobs.delete_receipts($1, $2::json)")).bind(origin).bind(relayed.get());
        match bounded(delete.fetch_one(target)).await.map_err(at(&route.target))? {
            0 => {
                let pruned = sqlx::query(self.schema.sql("SELECT jobs.receipts_pruned($1::json)")).bind(relayed.get());
                bounded(pruned.execute(source)).await.map_err(at(route.source))?;
                Ok(REQUEST_LIMIT)
            }
            _ => Ok(Duration::ZERO),
        }
    }
}

// --- [RECOVERY]

fn address(options: &PgConnectOptions) -> String { format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username())) }

const fn at<'route>(database: &'route str) -> impl FnOnce(JobsError) -> Interruption<'route> { move |error| Interruption { database, error } }

async fn retried<'attempt>(record: Record<'_>, attempt: impl Fn(Arc<OnceLock<Instant>>) -> BoxFuture<'attempt, Result<!, Interruption<'attempt>>>) -> ! {
    let delays = || [REQUEST_LIMIT, Duration::from_hours(1)].map(|most| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(most / 2).with_jitter().without_max_times().build());
    let [mut interrupted, mut refused] = delays();
    loop {
        let connected = Arc::<OnceLock<Instant>>::default();
        let Err(Interruption { database, error }) = attempt(Arc::clone(&connected)).await;
        connected.get().is_some_and(|since| since.elapsed() > REQUEST_LIMIT).then(|| [interrupted, refused] = delays());
        let wait = if error.is_transient() {
            tracing::warn!(database, error = %Report::new(&error), "Outbox relay interrupted");
            interrupted.next()
        } else {
            tracing::error!(database, error = %Report::new(&error), "Outbox relay refused");
            refused.next()
        };
        record(database, Some(error));
        sleep(wait.unwrap_or(REQUEST_LIMIT)).await;
    }
}
