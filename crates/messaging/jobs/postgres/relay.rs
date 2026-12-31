use core::{iter, time::Duration};
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use serde_json::value::RawValue;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use sqlx::{Acquire, PgConnection};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_util::task::{AbortOnDropHandle, TaskTracker};

use super::schema::Schema;
use super::{REQUEST_LIMIT, RETRY_INTERVAL, Reconnection, ask, connect_listener, receive_notification, subscribe_channels, with_application_name, with_request_timeout};
use crate::errors::JobsError;

// --- [TYPES] ---------------------------------------------------------------------------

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
        let ((reporting, failures), deliveries, options) = (watch::channel(BTreeMap::new()), TaskTracker::new(), &source.options);
        let address = format!("{}:{}/{}", options.get_host(), options.get_port(), options.get_database().unwrap_or(options.get_username()));
        let supervising = tokio::spawn(Arc::new(Source { address, login: source, failures: reporting, deliveries: deliveries.clone() }).supervise(logins));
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
    address: String,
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
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(with_application_name(&self.login.options));
        let (routes, mut routed) = watch::channel(None);
        let assigning = async {
            let mut deliveries = BTreeMap::new();
            loop {
                let (current, destinations) = (logins.borrow_and_update().clone(), routed.borrow_and_update().clone());
                if let Some(destinations) = destinations {
                    self.assign(&mut deliveries, destinations, &current).await;
                }
                tokio::select! {
                    _ = logins.changed() => {}
                    _ = routed.changed() => {}
                }
            }
        };
        tokio::select! {
            never = Reconnection { .. }.run(|| Box::pin(self.follow_routes(&routes)), |error| self.interrupted(&self.address, error)) => never,
            never = assigning => never,
            never = self.login.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn follow_routes(&self, routes: &watch::Sender<Option<BTreeMap<String, Option<Vec<String>>>>>) -> Result<!, JobsError> {
        let Login { options, schema } = &self.login;
        let mut listener = connect_listener(options).await?;
        subscribe_channels(schema, &mut listener, &[Some(String::new())]).await?;
        loop {
            let destinations = sqlx::query_as::<_, (String, Option<Vec<String>>)>(schema.sql("SELECT destination, sending FROM jobs.destinations()"));
            let destinations = with_request_timeout(destinations.fetch_all(&mut listener)).await?;
            self.report(&self.address, None);
            routes.send_replace(Some(destinations.into_iter().collect()));
            drop(receive_notification(&mut listener).await?);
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
        let is_gone = |destination: &String, _: &mut JobsError| *destination != self.address && !deliveries.contains_key(destination) && !destinations.contains_key(destination);
        self.failures.send_if_modified(|failures| failures.extract_if(.., is_gone).count() > 0);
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
        Reconnection { .. }.run(|| Box::pin(self.exchange(&destination, &login)), |error| self.interrupted(&destination, error)).await
    }

    async fn exchange(&self, destination: &str, Login { options, schema: receiving }: &Login) -> Result<!, JobsError> {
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
                unserved.iter().for_each(|error| tracing::warn!(destination, error = %Report::new(error), "Outbox messages wait for their queue"));
                self.report(destination, unserved);
            }
            sleep(next.pause()).await;
            reply = Some(next);
        }
    }

    // --- [FAILURES]

    fn interrupted(&self, destination: &str, error: JobsError) {
        if error.is_transient() {
            tracing::warn!(destination, error = %Report::new(&error), "Outbox relay interrupted");
        } else {
            tracing::error!(destination, error = %Report::new(&error), "Outbox relay refused");
        }
        self.report(destination, Some(error));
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
