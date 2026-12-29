use core::{future::pending, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::stream::{FuturesUnordered, StreamExt};
use itertools::Itertools;
use serde::Serialize;
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{ConnectOptions, PgConnection, types::Json};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use super::schema::{Contents, QueueLocation, Schema};
use super::{REQUEST_LIMIT, connect_listener, receive_notification, subscribe_channels, with_application_name, with_request_timeout};
use crate::errors::JobsError;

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

#[derive(PartialEq, Eq, Serialize)]
struct Route {
    id: Uuid,
    is_stream: bool,
}

struct Destination<'routes> {
    database: &'routes str,
    routes: &'routes BTreeMap<String, Route>,
    sent: Notify,
}

struct Exchange<'relay> {
    source: (PgConnection, &'relay Schema),
    target: (PgListener, &'relay Schema),
    receiver: Box<RawValue>,
    answers: Option<String>,
}

struct ConnectionRetry<'relay> {
    relay: &'relay OutboxRelay,
    database: &'relay str,
    delays: [ExponentialBackoff; 2],
    connected: Option<Instant>,
}

#[derive(Debug, derive_more::From)]
enum Interruption {
    #[from]
    Destination(JobsError),
    Source(JobsError),
}

impl RunningRelay {
    #[must_use]
    pub fn failures(&self) -> watch::Receiver<BTreeMap<String, JobsError>> { self.failures.clone() }

    pub async fn close(self) -> BTreeMap<String, JobsError> {
        self.relaying.abort();
        drop(self.relaying.await);
        self.failures.borrow().clone()
    }
}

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
        let address = self.address();
        let mut retry = ConnectionRetry::new(self, &address);
        loop {
            let Err(error) = Box::pin(self.serve_source(&mut retry)).await;
            retry.interrupted(error).await;
        }
    }

    async fn serve_source(&self, retry: &mut ConnectionRetry<'_>) -> Result<!, JobsError> {
        let mut listener = connect_listener(&self.options).await?;
        while !with_request_timeout(sqlx::query_scalar::<_, bool>(self.schema.sql("SELECT pg_try_advisory_lock(hashtextextended('jobs.relay', 0))")).fetch_one(&mut listener)).await? {
            self.record_failure(retry.database, None);
            sleep(RETRY_INTERVAL).await;
        }
        subscribe_channels(&self.schema, &mut listener, &[None, Some(String::new())]).await?;
        let mut routes = self.routes(&mut listener).await?;
        retry.connected(None);
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(with_application_name(&self.options));
        let delivering = async {
            loop {
                routes = self.follow_routes(&mut listener, &routes).await?;
            }
        };
        tokio::select! {
            interrupted = delivering => interrupted,
            never = self.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn routes(&self, listener: &mut PgListener) -> Result<HashMap<String, BTreeMap<String, Route>>, JobsError> {
        let stored = with_request_timeout(self.schema.queues(listener)).await?;
        let sent = stored.into_iter().filter_map(|(name, queue)| {
            let (is_publishing, holds_records) = (queue.is_publishing(), queue.holds(Contents::Records));
            let QueueLocation::Remote { app, database, is_stream } = queue.definition.location else { return None };
            let destination = Some(database.unwrap_or(app)).filter(|name| !name.is_empty())?;
            (is_publishing || holds_records && self.destinations.contains_key(&destination)).then_some((destination, (name, Route { id: queue.route, is_stream })))
        });
        Ok(sent.into_grouping_map().collect())
    }

    async fn follow_routes(&self, listener: &mut PgListener, routes: &HashMap<String, BTreeMap<String, Route>>) -> Result<HashMap<String, BTreeMap<String, Route>>, JobsError> {
        let destinations = routes.iter().map(|(database, routes)| Destination { database, routes, sent: Notify::new() }).collect::<Vec<_>>();
        let mut deliveries = destinations.iter().map(|destination| self.relay_messages(destination)).collect::<FuturesUnordered<_>>();
        let redefined = async {
            loop {
                match receive_notification(listener).await?.payload() {
                    "" => match self.routes(listener).await? {
                        current if current != *routes => break Ok(current),
                        _unchanged => {}
                    },
                    queue => destinations.iter().filter(|destination| destination.routes.contains_key(queue)).for_each(|destination| destination.sent.notify_one()),
                }
            }
        };
        let ended = tokio::select! {
            changed = redefined => changed,
            Some(interrupted) = deliveries.next() => Err(interrupted),
        };
        routes.keys().for_each(|database| self.record_failure(database, None));
        ended
    }

    // --- [DESTINATION]

    async fn relay_messages(&self, destination: &Destination<'_>) -> JobsError {
        let Destination { database, routes, .. } = *destination;
        let Some(login) = self.destinations.get(database) else {
            let error = JobsError::UnknownDestination { destination: database.to_owned(), queues: routes.keys().cloned().collect() };
            tracing::warn!(database, error = %Report::new(&error), "Outbox messages wait for a login to their destination");
            self.record_failure(database, Some(error));
            return pending().await;
        };
        let mut retry = ConnectionRetry::new(self, database);
        loop {
            match self.transfer(login, destination, &mut retry).await {
                Ok(()) => {}
                Err(Interruption::Source(error)) => return error,
                Err(Interruption::Destination(error)) => retry.interrupted(error).await,
            }
        }
    }

    async fn transfer(&self, (options, schema): &(PgConnectOptions, Schema), destination: &Destination<'_>, retry: &mut ConnectionRetry<'_>) -> Result<(), Interruption> {
        let mut target = connect_listener(options).await?;
        subscribe_channels(schema, &mut target, &[Some(String::new())]).await?;
        let opening = sqlx::query_as::<_, (Option<Vec<String>>, Box<RawValue>)>(schema.sql("SELECT missing, receiver FROM jobs.receiver($1::json)")).bind(Json(destination.routes));
        let (missing, receiver) = with_request_timeout(opening.fetch_one(&mut target)).await?;
        let missing = missing.map(|queues| JobsError::MissingQueues { destination: destination.database.to_owned(), queues });
        missing.iter().for_each(|error| tracing::warn!(database = destination.database, error = %Report::new(error), "Outbox messages wait for their queue"));
        let source = with_request_timeout(with_application_name(&self.options).connect()).await.map_err(Interruption::Source)?;
        retry.connected(missing);
        let mut exchange = Exchange { source: (source, &self.schema), target: (target, schema), receiver, answers: None };
        let mut pause = Duration::ZERO;
        loop {
            let (conflicts, batch) = exchange.next_batch().await.map_err(Interruption::Source)?;
            conflicts.iter().for_each(|conflict| tracing::error!(database = destination.database, conflict, "Outbox message conflicted with an earlier receipt or was refused"));
            tokio::select! {
                _ = timeout(batch.as_ref().map_or(REQUEST_LIMIT, |_| pause), destination.sent.notified()) => {}
                redefined = receive_notification(&mut exchange.target.0) => return Ok(redefined.map(drop).map_err(JobsError::from)?),
            }
            if let Some(batch) = batch {
                pause = exchange.accept(&batch).await?;
            }
        }
    }

    // --- [FAILURES]

    fn address(&self) -> String {
        let options = &self.options;
        format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username()))
    }

    fn record_failure(&self, database: &str, failure: Option<JobsError>) {
        self.failures.send_if_modified(|held| {
            let is_changed = held.remove(database).is_some() || failure.is_some();
            held.extend(failure.map(|failure| (database.to_owned(), failure)));
            is_changed
        });
    }
}

impl Exchange<'_> {
    async fn next_batch(&mut self) -> Result<(Vec<String>, Option<Box<RawValue>>), JobsError> {
        let (connection, schema) = &mut self.source;
        let next = sqlx::query_as(schema.sql("SELECT conflicts, batch FROM jobs.next_batch($1::json, $2::json)")).bind(self.receiver.get());
        with_request_timeout(next.bind(self.answers.replace("{}".to_owned())).fetch_one(connection)).await
    }

    async fn accept(&mut self, batch: &RawValue) -> Result<Duration, JobsError> {
        let (connection, schema) = &mut self.target;
        let accept = sqlx::query_scalar::<_, Option<String>>(schema.sql("SELECT jobs.accept_messages($1::json)::text")).bind(batch.get());
        let accepted = with_request_timeout(accept.fetch_one(connection)).await?;
        Ok(accepted.map_or(RETRY_INTERVAL, |answers| {
            self.answers = Some(answers);
            Duration::ZERO
        }))
    }
}

impl<'relay> ConnectionRetry<'relay> {
    fn new(relay: &'relay OutboxRelay, database: &'relay str) -> Self { Self { relay, database, delays: reconnect_backoffs(), connected: None } }

    fn connected(&mut self, failure: Option<JobsError>) {
        self.relay.record_failure(self.database, failure);
        self.connected = Some(Instant::now());
    }

    async fn interrupted(&mut self, error: JobsError) {
        let database = self.database;
        if self.connected.take().is_some_and(|since| since.elapsed() > REQUEST_LIMIT) {
            self.delays = reconnect_backoffs();
        }
        let [transient, refused] = &mut self.delays;
        let backoff = if error.is_transient() {
            tracing::warn!(database, error = %Report::new(&error), "Outbox relay interrupted");
            transient
        } else {
            tracing::error!(database, error = %Report::new(&error), "Outbox relay refused");
            refused
        };
        self.relay.record_failure(database, Some(error));
        sleep(backoff.next().unwrap_or(REQUEST_LIMIT)).await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reconnect_backoffs() -> [ExponentialBackoff; 2] {
    [REQUEST_LIMIT, Duration::from_hours(1)].map(|most| ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(most / 2).with_jitter().without_max_times().build())
}
