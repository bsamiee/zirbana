use core::{hash::BuildHasher, iter, time::Duration};
use std::collections::BTreeMap;
use std::error::Report;
use std::hash::RandomState;
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{Acquire, PgConnection};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::task::{AbortOnDropHandle, TaskTracker};

use super::schema::Schema;
use super::{REQUEST_LIMIT, SILENCE_LIMIT, ask, connect_listener, receive_notification, subscribe_channels, with_application_name, with_request_timeout};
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
    connection: Connection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    Untried,
    Open { since: Clocks },
    Lost { at: Clocks, delay: Duration },
}

impl Reconnection {
    pub const fn new(seed: u64) -> Self { Self { seed, outages: 0, refusals: 0, connection: Connection::Untried } }

    pub const fn connected(self, now: Clocks) -> Self { Self { connection: Connection::Open { since: now }, ..self } }

    pub fn interrupted(self, error: &JobsError, now: Clocks) -> Self {
        let has_held = matches!(self.connection, Connection::Open { since } if now.since(since) > REQUEST_LIMIT);
        let mut next = if has_held { Self::new(self.seed) } else { self };
        let (failures, limit) = if error.is_transient() { (&mut next.outages, REQUEST_LIMIT) } else { (&mut next.refusals, REFUSAL_LIMIT) };
        let delays = ExponentialBuilder::new().with_min_delay(RETRY_INTERVAL).with_max_delay(limit / 2).with_jitter().with_jitter_seed(self.seed).without_max_times();
        let delay = delays.build().nth(usize::from(*failures)).unwrap_or(limit);
        *failures = failures.saturating_add(1);
        Self { connection: Connection::Lost { at: now, delay }, ..next }
    }

    pub fn remaining(self, now: Clocks) -> Option<Duration> {
        let Connection::Lost { at, delay } = self.connection else { return None };
        delay.checked_sub(now.since(at)).filter(|remaining| !remaining.is_zero())
    }

    async fn elapsed(self) {
        while let Some(remaining) = self.remaining(Clocks::now()) {
            sleep(remaining.min(SILENCE_LIMIT)).await;
        }
    }
}

// --- [RELAYS]

#[derive(Debug, Clone)]
pub struct Login {
    pub options: PgConnectOptions,
    pub schema: Schema,
}

impl From<PgConnectOptions> for Login {
    fn from(options: PgConnectOptions) -> Self { Self { options, schema: Schema::default() } }
}

#[derive(Debug)]
pub struct OutboxRelay {
    supervising: AbortOnDropHandle<!>,
    deliveries: TaskTracker,
    destinations: watch::Sender<BTreeMap<String, Arc<Login>>>,
    failures: watch::Receiver<BTreeMap<String, JobsError>>,
}

impl OutboxRelay {
    pub const fn connections(transfers: usize) -> u64 { 2 + transfers as u64 }

    pub fn spawn(source: Login, destinations: impl IntoIterator<Item = (String, Login)>) -> Self {
        let (destinations, logins) = watch::channel(destinations.into_iter().map(|(destination, login)| (destination, Arc::new(login))).collect());
        let (reporting, failures) = watch::channel(BTreeMap::new());
        let deliveries = TaskTracker::new();
        let supervising = tokio::spawn(Arc::new(Source { login: source, failures: reporting, deliveries: deliveries.clone() }).supervise(logins));
        Self { supervising: AbortOnDropHandle::new(supervising), deliveries, destinations, failures }
    }

    pub fn connect(&self, destination: String, login: Login) { self.destinations.send_modify(|destinations| drop(destinations.insert(destination, Arc::new(login)))); }

    pub fn disconnect(&self, destination: &str) { self.destinations.send_if_modified(|destinations| destinations.remove(destination).is_some()); }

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
        let mut reply = None::<Reply>;
        loop {
            let exchanged = sending.exchange(Acquire::acquire(&mut source).await?, (receiving, Acquire::acquire(&mut target).await?), destination, reply.as_ref());
            let Some(next) = with_request_timeout(exchanged).await? else {
                let is_redefined = timeout(REQUEST_LIMIT, changed(&mut source, &mut target)).await.unwrap_or(Ok(false))?;
                reply = reply.filter(|_| !is_redefined);
                continue;
            };
            if reply.as_ref().is_none_or(|former| (&former.missing, &former.foreign) != (&next.missing, &next.foreign)) {
                let unserved = match next.unserved(destination, |_| true) {
                    Some(refusal @ JobsError::UnexpectedReceiver { .. }) if !next.serves => break Err(refusal),
                    unserved => unserved,
                };
                *reconnection = reconnection.connected(Clocks::now());
                unserved.iter().for_each(|error| tracing::warn!(destination, error = %Report::new(error), "Outbox messages wait for their queue"));
                self.report(destination, unserved);
            }
            sleep(next.pause()).await;
            reply = Some(next);
        }
    }

    // --- [FAILURES]

    async fn wait(&self, destination: &str, error: JobsError, reconnection: Reconnection) -> Reconnection {
        let next = reconnection.interrupted(&error, Clocks::now());
        if error.is_transient() {
            tracing::warn!(destination, error = %Report::new(&error), "Outbox relay interrupted");
        } else {
            tracing::error!(destination, error = %Report::new(&error), "Outbox relay refused");
        }
        self.report(destination, Some(error));
        next.elapsed().await;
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

#[derive(Debug, sqlx::FromRow)]
pub(super) struct Reply {
    text: String,
    serves: bool,
    is_busy: bool,
    missing: Vec<String>,
    foreign: Vec<String>,
}

impl Reply {
    pub(super) fn pause(&self) -> Duration { RETRY_INTERVAL * u32::from(self.is_busy) }

    pub(super) fn unserved(&self, destination: &str, is_asked: impl Fn(&str) -> bool) -> Option<JobsError> {
        let [foreign, missing] = [&self.foreign, &self.missing].map(|queues| queues.iter().filter(|queue| is_asked(queue)).cloned().collect::<Vec<_>>());
        let destination = destination.to_owned();
        match (foreign.as_slice(), missing.as_slice()) {
            ([_, ..], _) => Some(JobsError::UnexpectedReceiver { destination, queues: foreign }),
            ([], [_, ..]) => Some(JobsError::MissingQueues { destination, queues: missing }),
            ([], []) => None,
        }
    }
}

impl Schema {
    pub(super) async fn elect_relay(&self, source: &mut PgConnection, destination: &str) -> Result<bool, JobsError> { Ok(ask!(self, source, "jobs.elect_relay($1)", destination)) }

    pub(super) async fn resign_relay(&self, source: &mut PgConnection, destination: &str) -> Result<bool, JobsError> {
        Ok(ask!(self, source, "pg_advisory_unlock(jobs.lock_id('relay', $1))", destination))
    }

    pub(super) async fn exchange(&self, source: &mut PgConnection, (receiving, target): (&Self, &mut PgConnection), destination: &str, reply: Option<&Reply>) -> Result<Option<Reply>, JobsError> {
        let next = sqlx::query_as::<_, (Vec<String>, Option<Box<RawValue>>)>(self.sql("SELECT conflicts, batch FROM jobs.next_batch($1, $2::json)"));
        let (conflicts, batch) = next.bind(destination).bind(reply.map(|reply| reply.text.as_str())).fetch_one(source).await?;
        conflicts.iter().for_each(|conflict| tracing::error!(destination, conflict, "Outbox message conflicted with an earlier receipt or was refused"));
        let Some(batch) = batch else { return Ok(None) };
        let accept = sqlx::query_as::<_, Reply>(receiving.sql(
            "SELECT r::text AS text, (r->>'is_busy')::boolean AS is_busy, a.* FROM jobs.accept_messages($1::json) r CROSS JOIN LATERAL (
                 SELECT coalesce(bool_or(answer = 'served'), false) AS serves, coalesce(array_agg(queue) FILTER (WHERE answer = 'missing'), '{}') AS missing,
                        coalesce(array_agg(queue) FILTER (WHERE answer = 'foreign'), '{}') AS \"foreign\" FROM json_populate_recordset(NULL::jobs.route, r->'routes')) a",
        ));
        Ok(Some(accept.bind(batch.get()).fetch_one(target).await?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn seed(address: &str) -> u64 { RandomState::new().hash_one(address) }

async fn changed(source: &mut PgListener, target: &mut PgListener) -> Result<bool, JobsError> {
    tokio::select! {
        biased;
        redefined = receive_notification(target) => Ok(redefined.map(|_| true)?),
        sent = receive_notification(source) => {
            drop(sent?);
            iter::from_fn(|| source.next_buffered()).for_each(drop);
            Ok(false)
        }
    }
}
