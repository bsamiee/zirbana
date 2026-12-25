use core::future::pending;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::value::RawValue;
use sqlx::ConnectOptions;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::AbortOnDropHandle;

use super::schema::{Contents, Schema};
use super::{REQUEST_LIMIT, bounded, listener, named, received};
use crate::errors::{ErrorCode, JobsError};

// --- [VALUES] --------------------------------------------------------------------------

const RETRY_INTERVAL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct OutboxRelay {
    options: PgConnectOptions,
    schema: Schema,
    destinations: BTreeMap<String, (PgConnectOptions, Schema)>,
    failures: watch::Sender<BTreeMap<String, JobsError>>,
}

#[derive(Debug)]
pub struct RunningRelay {
    relaying: AbortOnDropHandle<!>,
    failures: watch::Receiver<BTreeMap<String, JobsError>>,
}

struct Reach<'relay> {
    relay: &'relay OutboxRelay,
    database: String,
    delays: [ExponentialBackoff; 2],
    connected: Option<Instant>,
}

#[derive(Debug, derive_more::From)]
enum Interruption {
    #[from]
    Destination(JobsError),
    Source(JobsError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl RunningRelay {
    #[must_use]
    pub fn failures(&self) -> watch::Receiver<BTreeMap<String, JobsError>> { self.failures.clone() }

    pub async fn close(self) -> BTreeMap<String, JobsError> {
        self.relaying.abort();
        drop(self.relaying.await);
        self.failures.borrow().clone()
    }
}

// --- [SOURCE]

impl OutboxRelay {
    #[must_use]
    pub fn new(options: PgConnectOptions, schema: Schema) -> Self { Self { options, schema, destinations: BTreeMap::new(), failures: watch::Sender::default() } }

    #[must_use]
    pub fn with_destination(mut self, database: String, options: PgConnectOptions, schema: Schema) -> Self {
        self.destinations.insert(database, (options, schema));
        self
    }

    #[must_use]
    pub const fn connections(transfers: usize) -> u64 { 2 + transfers as u64 }

    #[must_use]
    pub fn spawn(self) -> RunningRelay {
        let failures = self.failures.subscribe();
        RunningRelay { relaying: AbortOnDropHandle::new(tokio::spawn(async move { self.run().await })), failures }
    }

    pub async fn run(&self) -> ! {
        let mut reach = Reach::new(self, self.address());
        loop {
            let Err(error) = Box::pin(self.serve(&mut reach)).await;
            reach.interrupted(error).await;
        }
    }

    async fn serve(&self, reach: &mut Reach<'_>) -> Result<!, JobsError> {
        let mut listener = listener(&self.options).await?;
        while !bounded(sqlx::query_scalar::<_, bool>(self.schema.sql("SELECT pg_try_advisory_lock(hashtextextended('jobs.relay', 0))")).fetch_one(&mut listener)).await? {
            self.record(&reach.database, None);
            sleep(RETRY_INTERVAL).await;
        }
        self.schema.listen(&mut listener, &[None, Some(String::new())]).await?;
        let mut routes = self.routes(&mut listener).await?;
        reach.connected(None);
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(named(&self.options));
        let delivering = async {
            loop {
                routes = self.follow(&mut listener, &routes).await?;
            }
        };
        tokio::select! {
            interrupted = delivering => interrupted,
            never = self.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn routes(&self, listener: &mut PgListener) -> Result<BTreeMap<String, BTreeSet<String>>, JobsError> {
        let stored = bounded(self.schema.queues(listener)).await?;
        let sent = stored.into_iter().filter_map(|(queue, held)| {
            let destination = held.destination().filter(|database| !database.is_empty())?;
            (held.is_publishing() || held.holds(Contents::Records) && self.destinations.contains_key(destination)).then(|| (destination.to_owned(), queue))
        });
        Ok(sent.fold(BTreeMap::new(), |mut routes, (destination, queue)| {
            routes.entry(destination).or_default().insert(queue);
            routes
        }))
    }

    async fn follow(&self, listener: &mut PgListener, stated: &BTreeMap<String, BTreeSet<String>>) -> Result<BTreeMap<String, BTreeSet<String>>, JobsError> {
        let routes = stated.iter().map(|(database, queues)| {
            let (sent, sends) = watch::channel(());
            (self.supply(database, queues, sends), (queues, sent))
        });
        let (mut deliveries, routes): (FuturesUnordered<_>, Vec<_>) = routes.unzip();
        let redefined = async {
            loop {
                match received(listener).await?.payload() {
                    "" => match self.routes(listener).await? {
                        read if read != *stated => break Ok(read),
                        _ => {}
                    },
                    queue => routes.iter().filter(|(queues, _)| queues.contains(queue)).for_each(|(_, sent)| sent.send_replace(())),
                }
            }
        };
        let ended = tokio::select! {
            changed = redefined => changed,
            Some(interrupted) = deliveries.next() => Err(interrupted),
        };
        stated.keys().for_each(|database| self.record(database, None));
        ended
    }

    // --- [DESTINATION]

    async fn supply(&self, database: &str, queues: &BTreeSet<String>, mut sends: watch::Receiver<()>) -> JobsError {
        let Some(login) = self.destinations.get(database) else {
            let error = JobsError::UnknownDestination { destination: database.to_owned(), queues: queues.iter().cloned().collect() };
            tracing::warn!(database, error = %Report::new(&error), "Outbox messages wait for a login to their destination");
            self.record(database, Some(error));
            return pending().await;
        };
        let mut reach = Reach::new(self, database.to_owned());
        loop {
            match self.transfer(login, queues, &mut sends, &mut reach).await {
                Ok(()) => {}
                Err(Interruption::Source(error)) => return error,
                Err(Interruption::Destination(error)) => reach.interrupted(error).await,
            }
        }
    }

    async fn transfer(&self, (options, schema): &(PgConnectOptions, Schema), queues: &BTreeSet<String>, sends: &mut watch::Receiver<()>, reach: &mut Reach<'_>) -> Result<(), Interruption> {
        let selected = queues.iter().map(String::as_str).collect::<Vec<_>>();
        let mut target = listener(options).await?;
        schema.listen(&mut target, &[Some(String::new())]).await?;
        let stored = sqlx::query_scalar::<_, Box<RawValue>>(schema.sql("SELECT jobs.local_queues($1)")).bind(selected.as_slice());
        let local = bounded(stored.fetch_one(&mut target)).await?;
        let found = sqlx::query(schema.sql("SELECT count(jobs.require_local_queue(name, NULL)) FROM unnest($1::text[]) name")).bind(selected.as_slice());
        let absent = match bounded(found.execute(&mut target)).await {
            Err(error) if matches!(error.code(), Some(ErrorCode::UnknownQueue | ErrorCode::WrongQueueKind)) => {
                tracing::warn!(database = reach.database, error = %Report::new(&error), "Outbox messages wait for their queue");
                Some(error)
            }
            found => found.map(|_| None)?,
        };
        let mut source = bounded(named(&self.options).connect()).await.map_err(Interruption::Source)?;
        reach.connected(absent);
        let mut answers = None::<String>;
        loop {
            let next = sqlx::query_as::<_, (Vec<String>, Option<Box<RawValue>>)>(self.schema.sql("SELECT conflicts, batch FROM jobs.next_batch($1::json, $2::json)"));
            let (conflicts, batch) = bounded(next.bind(local.get()).bind(answers).fetch_one(&mut source)).await.map_err(Interruption::Source)?;
            (!conflicts.is_empty()).then(|| tracing::error!(database = self.address(), ?conflicts, "Outbox messages conflict with earlier receipts or were refused"));
            let (idle, accepted) = match batch {
                None => (REQUEST_LIMIT, None),
                Some(batch) => {
                    let accept = sqlx::query_scalar::<_, Option<String>>(schema.sql("SELECT jobs.accept_messages($1::json)::text")).bind(batch.get());
                    let accepted = bounded(accept.fetch_one(&mut target)).await?;
                    (accepted.as_ref().map_or(RETRY_INTERVAL, |_| Duration::ZERO), accepted)
                }
            };
            answers = accepted.or_else(|| Some("[]".to_owned()));
            tokio::select! {
                _ = timeout(idle, sends.changed()) => {}
                redefined = received(&mut target) => return Ok(redefined.map(drop).map_err(JobsError::from)?),
            }
        }
    }

    // --- [FAILURES]

    fn address(&self) -> String {
        let options = &self.options;
        format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username()))
    }

    fn record(&self, database: &str, failure: Option<JobsError>) {
        self.failures.send_if_modified(|held| {
            let is_changed = held.remove(database).is_some() || failure.is_some();
            held.extend(failure.map(|failure| (database.to_owned(), failure)));
            is_changed
        });
    }
}

impl<'relay> Reach<'relay> {
    fn new(relay: &'relay OutboxRelay, database: String) -> Self { Self { relay, database, delays: delays(), connected: None } }

    fn connected(&mut self, failure: Option<JobsError>) {
        self.relay.record(&self.database, failure);
        self.connected = Some(Instant::now());
    }

    async fn interrupted(&mut self, error: JobsError) {
        let Self { relay, database, delays: held, connected } = self;
        connected.take().is_some_and(|since| since.elapsed() > REQUEST_LIMIT).then(|| *held = delays());
        let [transient, refused] = held;
        let wait = if error.is_transient() {
            tracing::warn!(database, error = %Report::new(&error), "Outbox relay interrupted");
            transient.next()
        } else {
            tracing::error!(database, error = %Report::new(&error), "Outbox relay refused");
            refused.next()
        };
        relay.record(database, Some(error));
        sleep(wait.unwrap_or(REQUEST_LIMIT)).await;
    }
}

fn delays() -> [ExponentialBackoff; 2] {
    [REQUEST_LIMIT, Duration::from_hours(1)].map(|most| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(most / 2).with_jitter().without_max_times().build())
}
