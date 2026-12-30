use core::{hash::BuildHasher, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::hash::RandomState;
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{Acquire, PgConnection, types::Json};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::{AbortOnDropHandle, TaskTracker};

use super::schema::Schema;
use super::{REQUEST_LIMIT, SILENCE_LIMIT, connect_listener, receive_notification, subscribe_channels, with_application_name, with_request_timeout};
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const REFUSAL_LIMIT: Duration = Duration::from_hours(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RETRIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clocks {
    pub monotonic: Instant,
    pub wall: Timestamp,
}

impl Clocks {
    #[must_use]
    pub fn now() -> Self { Self { monotonic: Instant::now(), wall: Timestamp::now() } }

    fn since(self, earlier: Self) -> Duration {
        let wall = Duration::try_from(self.wall.duration_since(earlier.wall)).unwrap_or_default();
        self.monotonic.saturating_duration_since(earlier.monotonic).max(wall)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reconnection {
    seed: u64,
    outages: u8,
    refusals: u8,
    connected: Option<Clocks>,
}

impl Reconnection {
    #[must_use]
    pub const fn new(seed: u64) -> Self { Self { seed, outages: 0, refusals: 0, connected: None } }

    #[must_use]
    pub const fn connected(self, now: Clocks) -> Self { Self { connected: Some(now), ..self } }

    #[must_use]
    pub fn interrupted(self, error: &JobsError, now: Clocks) -> (Self, Wait) {
        let former = self.connected.filter(|&since| now.since(since) > REQUEST_LIMIT).map_or(self, |_| Self::new(self.seed));
        let (next, failures, limit) = if error.is_transient() {
            (Self { outages: former.outages.saturating_add(1), ..former }, former.outages, REQUEST_LIMIT)
        } else {
            (Self { refusals: former.refusals.saturating_add(1), ..former }, former.refusals, REFUSAL_LIMIT)
        };
        let delays = ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(limit / 2).with_jitter().with_jitter_seed(self.seed).without_max_times();
        (Self { connected: None, ..next }, Wait { since: now, delay: delays.build().nth(failures.into()).unwrap_or(limit) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait {
    since: Clocks,
    delay: Duration,
}

impl Wait {
    #[must_use]
    pub fn remaining(self, now: Clocks) -> Option<Duration> { self.delay.checked_sub(now.since(self.since)).filter(|remaining| !remaining.is_zero()) }

    async fn elapsed(self) {
        while let Some(remaining) = self.remaining(Clocks::now()) {
            sleep(remaining.min(SILENCE_LIMIT)).await;
        }
    }
}

// --- [RELAYS]

#[derive(Debug)]
struct Login {
    options: PgConnectOptions,
    schema: Schema,
}

#[derive(Debug)]
pub struct OutboxRelay {
    source: Login,
    destinations: BTreeMap<String, Arc<Login>>,
}

impl OutboxRelay {
    #[must_use]
    pub const fn new(options: PgConnectOptions, schema: Schema) -> Self { Self { source: Login { options, schema }, destinations: BTreeMap::new() } }

    #[must_use]
    pub fn with_destination(mut self, destination: String, options: PgConnectOptions, schema: Schema) -> Self {
        self.destinations.insert(destination, Arc::new(Login { options, schema }));
        self
    }

    #[must_use]
    pub const fn connections(transfers: usize) -> u64 { 2 + transfers as u64 }

    #[must_use]
    pub fn spawn(self) -> RunningRelay {
        let (destinations, logins) = watch::channel(self.destinations);
        let (reporting, failures) = watch::channel(BTreeMap::new());
        let deliveries = TaskTracker::new();
        let supervising = tokio::spawn(Arc::new(Source { login: self.source, failures: reporting, deliveries: deliveries.clone() }).supervise(logins));
        RunningRelay { supervising: AbortOnDropHandle::new(supervising), deliveries, destinations, failures }
    }
}

#[derive(Debug)]
pub struct RunningRelay {
    supervising: AbortOnDropHandle<!>,
    deliveries: TaskTracker,
    destinations: watch::Sender<BTreeMap<String, Arc<Login>>>,
    failures: watch::Receiver<BTreeMap<String, JobsError>>,
}

impl RunningRelay {
    pub fn connect(&self, destination: String, options: PgConnectOptions, schema: Schema) {
        self.destinations.send_modify(|destinations| drop(destinations.insert(destination, Arc::new(Login { options, schema }))));
    }

    pub fn disconnect(&self, destination: &str) { self.destinations.send_if_modified(|destinations| destinations.remove(destination).is_some()); }

    #[must_use]
    pub fn failures(&self) -> watch::Receiver<BTreeMap<String, JobsError>> { self.failures.clone() }

    pub async fn close(self) -> BTreeMap<String, JobsError> {
        self.supervising.abort();
        drop(self.supervising.await);
        self.deliveries.close();
        self.deliveries.wait().await;
        self.failures.borrow().clone()
    }
}

#[derive(Debug)]
struct Source {
    login: Login,
    failures: watch::Sender<BTreeMap<String, JobsError>>,
    deliveries: TaskTracker,
}

#[derive(Debug)]
struct Delivery {
    login: Arc<Login>,
    delivering: AbortOnDropHandle<!>,
}

impl Source {
    async fn supervise(self: Arc<Self>, mut logins: watch::Receiver<BTreeMap<String, Arc<Login>>>) -> ! {
        let options = &self.login.options;
        let address = format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username()));
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(with_application_name(options));
        let mut reconnection = Reconnection::new(seed(&address));
        let mut deliveries = BTreeMap::new();
        let supervising = async {
            loop {
                let Err(error) = Box::pin(self.follow_destinations(&address, &mut logins, &mut deliveries, &mut reconnection)).await;
                reconnection = self.wait(&address, error, reconnection).await;
            }
        };
        tokio::select! {
            never = supervising => never,
            never = self.login.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn follow_destinations(
        self: &Arc<Self>,
        address: &str,
        logins: &mut watch::Receiver<BTreeMap<String, Arc<Login>>>,
        deliveries: &mut BTreeMap<String, Delivery>,
        reconnection: &mut Reconnection,
    ) -> Result<!, JobsError> {
        let Login { options, schema } = &self.login;
        let mut listener = connect_listener(options).await?;
        subscribe_channels(schema, &mut listener, &[Some(String::new())]).await?;
        loop {
            let destinations = sqlx::query_as::<_, (String, Option<Vec<String>>)>(schema.sql("SELECT destination, sending FROM jobs.destinations()"));
            let destinations = with_request_timeout(destinations.fetch_all(&mut listener)).await?.into_iter().collect();
            *reconnection = reconnection.connected(Clocks::now());
            self.report(address, None);
            let current = logins.borrow_and_update().clone();
            self.assign(deliveries, destinations, &current).await;
            tokio::select! {
                _ = logins.changed() => {}
                redefined = receive_notification(&mut listener) => drop(redefined?),
            }
        }
    }

    async fn assign(self: &Arc<Self>, deliveries: &mut BTreeMap<String, Delivery>, destinations: BTreeMap<String, Option<Vec<String>>>, logins: &BTreeMap<String, Arc<Login>>) {
        let is_replaced = |destination: &String, delivery: &mut Delivery| {
            let is_current = |login: &Arc<Login>| destinations.contains_key(destination) && Arc::ptr_eq(login, &delivery.login);
            !logins.get(destination).is_some_and(is_current)
        };
        for (_, Delivery { delivering, .. }) in deliveries.extract_if(.., is_replaced).collect::<Vec<_>>() {
            delivering.abort();
            drop(delivering.await);
        }
        self.failures.send_if_modified(|failures| failures.extract_if(.., |destination, _| !deliveries.contains_key(destination) && !destinations.contains_key(destination)).count() > 0);
        for (destination, sending) in destinations {
            match (logins.get(&destination), sending) {
                (Some(login), _) => {
                    deliveries.entry(destination).or_insert_with_key(|destination| {
                        self.report(destination, None);
                        let delivering = self.deliveries.spawn(Arc::clone(self).deliver(destination.clone(), Arc::clone(login)));
                        Delivery { login: Arc::clone(login), delivering: AbortOnDropHandle::new(delivering) }
                    });
                }
                (None, Some(queues)) => {
                    let error = JobsError::UnknownDestination { destination: destination.clone(), queues };
                    tracing::warn!(destination, error = %Report::new(&error), "Outbox messages wait for a login to their destination");
                    self.report(&destination, Some(error));
                }
                (None, None) => self.report(&destination, None),
            }
        }
    }

    // --- [DELIVERY]

    async fn deliver(self: Arc<Self>, destination: String, login: Arc<Login>) -> ! {
        let mut reconnection = Reconnection::new(seed(&destination));
        loop {
            let Err(error) = Box::pin(self.exchange(&destination, &login, &mut reconnection)).await;
            reconnection = self.wait(&destination, error, reconnection).await;
        }
    }

    async fn exchange(&self, destination: &str, Login { options, schema: receiving }: &Login, reconnection: &mut Reconnection) -> Result<!, JobsError> {
        let Login { options: own, schema: sending } = &self.login;
        let mut source = connect_listener(own).await?;
        while !with_request_timeout(sending.elect_relay(Acquire::acquire(&mut source).await?, destination)).await? {
            self.report(destination, None);
            sleep(RETRY_INTERVAL).await;
        }
        subscribe_channels(sending, &mut source, &[None, Some(String::new())]).await?;
        let mut target = connect_listener(options).await?;
        subscribe_channels(receiving, &mut target, &[Some(String::new())]).await?;
        loop {
            let answer = with_request_timeout(sending.meet(Acquire::acquire(&mut source).await?, (receiving, Acquire::acquire(&mut target).await?), destination)).await?;
            while !with_request_timeout(sending.open_routes(Acquire::acquire(&mut source).await?, &answer)).await? {}
            let unserved = answer.unserved(destination)?;
            *reconnection = reconnection.connected(Clocks::now());
            unserved.iter().for_each(|error| tracing::warn!(destination, error = %Report::new(error), "Outbox messages wait for their queue"));
            self.report(destination, unserved);
            self.forward(destination, (&mut source, sending), (&mut target, receiving), &answer).await?;
        }
    }

    async fn forward(&self, destination: &str, (source, sending): (&mut PgListener, &Schema), (target, receiving): (&mut PgListener, &Schema), answer: &Answer) -> Result<(), JobsError> {
        let (mut answers, mut pause) = (None::<String>, Duration::ZERO);
        loop {
            let batch = with_request_timeout(sending.next_batch(Acquire::acquire(&mut *source).await?, destination, answer, answers.as_deref())).await?;
            match timeout(batch.as_ref().map_or(REQUEST_LIMIT, |_| pause), answer.woken(source, target, batch.as_deref())).await {
                Ok(Ok(Wake::Redefined)) => break Ok(()),
                Ok(Err(error)) => break Err(error),
                Ok(Ok(Wake::Sent)) | Err(_) => {}
            }
            let accepted = match &batch {
                Some(batch) => with_request_timeout(receiving.accept(Acquire::acquire(&mut *target).await?, batch)).await?,
                None => Accepted::default(),
            };
            (answers, pause) = (Some(accepted.answers), accepted.pause);
        }
    }

    // --- [FAILURES]

    async fn wait(&self, destination: &str, error: JobsError, reconnection: Reconnection) -> Reconnection {
        let (next, wait) = reconnection.interrupted(&error, Clocks::now());
        if error.is_transient() {
            tracing::warn!(destination, error = %Report::new(&error), "Outbox relay interrupted");
        } else {
            tracing::error!(destination, error = %Report::new(&error), "Outbox relay refused");
        }
        self.report(destination, Some(error));
        wait.elapsed().await;
        next
    }

    fn report(&self, destination: &str, failure: Option<JobsError>) {
        self.failures.send_if_modified(|failures| {
            let is_changed = failures.remove(destination).is_some() || failure.is_some();
            failures.extend(failure.map(|failure| (destination.to_owned(), failure)));
            is_changed
        });
    }
}

// --- [EXCHANGES]

enum Wake {
    Sent,
    Redefined,
}

#[derive(Debug)]
pub(super) struct Answer {
    text: Box<RawValue>,
    queues: Answered,
}

#[derive(Debug, Deserialize)]
struct Answered {
    served: BTreeSet<String>,
    missing: Vec<String>,
    foreign: Vec<String>,
}

impl Answer {
    fn unserved(&self, destination: &str) -> Result<Option<JobsError>, JobsError> {
        let destination = destination.to_owned();
        match &self.queues {
            Answered { served, foreign, .. } if !foreign.is_empty() => {
                let error = JobsError::UnexpectedReceiver { destination, queues: foreign.clone() };
                if served.is_empty() { Err(error) } else { Ok(Some(error)) }
            }
            Answered { missing, .. } if !missing.is_empty() => Ok(Some(JobsError::MissingQueues { destination, queues: missing.clone() })),
            Answered { .. } => Ok(None),
        }
    }

    pub(super) fn serves(&self, queue: &str, destination: &str) -> Result<(), JobsError> {
        let (destination, queues) = (destination.to_owned(), vec![queue.to_owned()]);
        match &self.queues {
            Answered { served, .. } if served.contains(queue) => Ok(()),
            Answered { foreign, .. } if foreign.iter().any(|unserved| unserved == queue) => Err(JobsError::UnexpectedReceiver { destination, queues }),
            Answered { .. } => Err(JobsError::MissingQueues { destination, queues }),
        }
    }

    async fn woken(&self, source: &mut PgListener, target: &mut PgListener, waiting: Option<&RawValue>) -> Result<Wake, JobsError> {
        loop {
            tokio::select! {
                biased;
                redefined = receive_notification(target) => break Ok(redefined.map(|_| Wake::Redefined)?),
                notified = receive_notification(source) => match notified?.payload() {
                    "" => break Ok(Wake::Redefined),
                    queue if waiting.is_none() && self.queues.served.contains(queue) => break Ok(Wake::Sent),
                    _ => {}
                },
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Accepted {
    pub(super) answers: String,
    pub(super) pause: Duration,
}

impl Default for Accepted {
    fn default() -> Self { Self { answers: "{}".to_owned(), pause: Duration::ZERO } }
}

impl Schema {
    pub(super) async fn elect_relay(&self, source: &mut PgConnection, destination: &str) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.elect_relay($1)")).bind(destination).fetch_one(source).await?)
    }

    pub(super) async fn resign_relay(&self, source: &mut PgConnection, destination: &str) -> Result<(), JobsError> {
        Ok(sqlx::query(self.sql("SELECT jobs.resign_relay($1)")).bind(destination).execute(source).await.map(drop)?)
    }

    pub(super) async fn meet(&self, source: &mut PgConnection, (receiving, target): (&Self, &mut PgConnection), destination: &str) -> Result<Answer, JobsError> {
        let routes = sqlx::query_scalar::<_, Box<RawValue>>(self.sql("SELECT jobs.routes($1)")).bind(destination).fetch_one(source).await?;
        let meet = "SELECT answer, json_build_object('served', ARRAY(SELECT json_object_keys(answer->'routes')), 'missing', answer->'missing', 'foreign', answer->'foreign')
                    FROM jobs.receiver($1::json) answer";
        let meeting = sqlx::query_as::<_, (Box<RawValue>, Json<Answered>)>(receiving.sql(meet));
        let (text, Json(queues)) = meeting.bind(routes.get()).fetch_one(target).await?;
        Ok(Answer { text, queues })
    }

    pub(super) async fn open_routes(&self, source: &mut PgConnection, answer: &Answer) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.open_routes($1::json)")).bind(answer.text.get()).fetch_one(source).await?)
    }

    pub(super) async fn next_batch(&self, source: &mut PgConnection, destination: &str, answer: &Answer, answers: Option<&str>) -> Result<Option<Box<RawValue>>, JobsError> {
        let next = sqlx::query_as::<_, (Vec<String>, Option<Box<RawValue>>)>(self.sql("SELECT conflicts, batch FROM jobs.next_batch($1::json, $2::json)"));
        let (conflicts, batch) = next.bind(answer.text.get()).bind(answers).fetch_one(source).await?;
        conflicts.iter().for_each(|conflict| tracing::error!(destination, conflict, "Outbox message conflicted with an earlier receipt or was refused"));
        Ok(batch)
    }

    pub(super) async fn accept(&self, target: &mut PgConnection, batch: &RawValue) -> Result<Accepted, JobsError> {
        let accept = sqlx::query_as::<_, (String, bool)>(self.sql("SELECT answers::text, (answers->>'is_busy')::boolean FROM jobs.accept_messages($1::json) answers"));
        let (answers, is_busy) = accept.bind(batch.get()).fetch_one(target).await?;
        Ok(Accepted { answers, pause: if is_busy { RETRY_INTERVAL } else { Duration::ZERO } })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn seed(address: &str) -> u64 { RandomState::new().hash_one(address) }
