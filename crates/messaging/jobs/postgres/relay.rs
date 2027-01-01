use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Deserializer;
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

    pub fn failures(&self) -> watch::Receiver<BTreeMap<String, JobsError>> { self.failures.clone() }

    pub fn connect(&self, destination: String, login: Login) { self.destinations.send_modify(|destinations| drop(destinations.insert(destination, Arc::new(login)))); }
    pub fn disconnect(&self, destination: &str) { self.destinations.send_if_modified(|destinations| destinations.remove(destination).is_some()); }

    pub async fn close(self) -> BTreeMap<String, JobsError> {
        self.supervising.abort();
        drop(self.supervising.await);
        self.deliveries.close();
        self.deliveries.wait().await;
        self.failures.borrow().clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    Served,
    Busy,
    Moved,
    Missing,
    Foreign,
}

#[derive(Debug, Deserialize)]
struct Route {
    queue: String,
    answer: Answer,
}

#[derive(Debug)]
pub(super) struct Reply {
    text: Box<RawValue>,
    routes: Vec<Route>,
}

impl Reply {
    fn answered(&self, answer: Answer) -> impl Iterator<Item = &str> { self.routes.iter().filter(move |route| route.answer == answer).map(|route| route.queue.as_str()) }

    pub(super) fn pause(&self) -> Duration { RETRY_INTERVAL * u32::from(self.answered(Answer::Busy).next().is_some()) }

    pub(super) fn unserved(&self, destination: &str, is_asked: impl Fn(&str) -> bool) -> Option<JobsError> {
        let [foreign, missing] = [Answer::Foreign, Answer::Missing].map(|answer| self.answered(answer).filter(|queue| is_asked(queue)).map(str::to_owned).collect::<Vec<_>>());
        let destination = destination.to_owned();
        match (foreign.as_slice(), missing.as_slice()) {
            ([_, ..], _) => Some(JobsError::UnexpectedReceiver { destination, queues: foreign }),
            ([], [_, ..]) => Some(JobsError::MissingQueues { destination, queues: missing }),
            ([], []) => None,
        }
    }
}

#[derive(Debug)]
struct Source {
    address: String,
    login: Login,
    failures: watch::Sender<BTreeMap<String, JobsError>>,
    deliveries: TaskTracker,
}

impl Source {
    async fn supervise(self: Arc<Self>, logins: watch::Receiver<BTreeMap<String, Arc<Login>>>) -> ! {
        let maintained = PgPoolOptions::new().max_connections(1).connect_lazy_with(with_application_name(&self.login.options));
        let (routes, routed) = watch::channel(BTreeMap::new());
        tokio::select! {
            never = Reconnection { .. }.run(|| Box::pin(self.follow_routes(&routes)), |error| self.interrupted(&self.address, error)) => never,
            never = self.assign(&logins, routed) => never,
            never = self.login.schema.keep_maintained(&maintained) => never,
        }
    }

    async fn follow_routes(&self, routes: &watch::Sender<BTreeMap<String, Option<Vec<String>>>>) -> Result<!, JobsError> {
        let Login { options, schema } = &self.login;
        let mut listener = connect_listener(options).await?;
        subscribe_channels(schema, &mut listener, &[Some(String::new())]).await?;
        loop {
            let destinations = with_request_timeout(async { Ok::<_, JobsError>(ask!(schema, &mut listener, "jobs.destinations()")) }).await?;
            self.report(&self.address, None);
            routes.send_replace(destinations);
            drop(receive_notification(&mut listener).await?);
        }
    }

    async fn assign(self: &Arc<Self>, logins: &watch::Receiver<BTreeMap<String, Arc<Login>>>, mut routed: watch::Receiver<BTreeMap<String, Option<Vec<String>>>>) -> ! {
        let mut deliveries = BTreeMap::<String, AbortOnDropHandle<!>>::new();
        loop {
            let destinations = routed.borrow_and_update().keys().cloned().collect::<BTreeSet<_>>();
            for (destination, delivering) in deliveries.extract_if(.., |destination, _| !destinations.contains(destination)).collect::<Vec<_>>() {
                delivering.abort();
                drop(delivering.await);
                self.report(&destination, None);
            }
            for destination in destinations {
                deliveries.entry(destination).or_insert_with_key(|destination| {
                    let delivering = Arc::clone(self).deliver(destination.clone(), logins.clone(), routed.clone());
                    AbortOnDropHandle::new(self.deliveries.spawn(delivering))
                });
            }
            drop(routed.changed().await);
        }
    }

    async fn deliver(self: Arc<Self>, destination: String, mut logins: watch::Receiver<BTreeMap<String, Arc<Login>>>, mut routed: watch::Receiver<BTreeMap<String, Option<Vec<String>>>>) -> ! {
        loop {
            let login = logins.borrow_and_update().get(&destination).cloned();
            let is_replaced = |logins: &BTreeMap<String, Arc<Login>>| logins.get(&destination).map(Arc::as_ptr) != login.as_ref().map(Arc::as_ptr);
            let delivering = async {
                let Some(login) = &login else {
                    loop {
                        let sending = routed.borrow_and_update().get(&destination).cloned().flatten();
                        let unknown = sending.map(|queues| JobsError::UnknownDestination { destination: destination.clone(), queues });
                        unknown.iter().for_each(|error| tracing::warn!(destination, error = %Report::new(error), "Outbox messages wait for a login to their destination"));
                        self.report(&destination, unknown);
                        drop(routed.changed().await);
                    }
                };
                self.report(&destination, None);
                Reconnection { .. }.run(|| Box::pin(self.exchange(&destination, login)), |error| self.interrupted(&destination, error)).await
            };
            tokio::select! {
                never = delivering => never,
                Ok(()) = async { logins.wait_for(is_replaced).await.map(drop) } => {}
            }
        }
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
            let is_changed = |former: &Reply| [Answer::Foreign, Answer::Missing].into_iter().any(|answer| former.answered(answer).ne(next.answered(answer)));
            if reply.as_ref().is_none_or(is_changed) {
                let unserved = match next.unserved(destination, |_| true) {
                    Some(refusal @ JobsError::UnexpectedReceiver { .. }) if next.answered(Answer::Served).next().is_none() => break Err(refusal),
                    unserved => unserved,
                };
                unserved.iter().for_each(|error| tracing::warn!(destination, error = %Report::new(error), "Outbox messages wait for their queue"));
                self.report(destination, unserved);
            }
            sleep(next.pause()).await;
            reply = Some(next);
        }
    }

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Schema {
    pub(super) async fn elect_relay(&self, source: &mut PgConnection, destination: &str) -> Result<bool, JobsError> { Ok(ask!(self, source, "jobs.elect_relay($1)", destination)) }

    pub(super) async fn resign_relay(&self, source: &mut PgConnection, destination: &str) -> Result<bool, JobsError> {
        Ok(ask!(self, source, "pg_advisory_unlock(jobs.lock_id('relay', $1))", destination))
    }

    pub(super) async fn exchange(&self, source: &mut PgConnection, (receiving, target): (&Self, &mut PgConnection), destination: &str, reply: Option<&Reply>) -> Result<Option<Reply>, JobsError> {
        #[derive(Deserialize)]
        struct Next {
            conflicts: Vec<String>,
            batch: Option<Box<RawValue>>,
        }
        let Next { conflicts, batch } = ask!(self, source, "jobs.next_batch($1, $2::json)", destination, reply.map(|reply| reply.text.get()));
        conflicts.iter().for_each(|conflict| tracing::error!(destination, conflict, "Outbox message conflicted with an earlier receipt or was refused"));
        let Some(batch) = batch else { return Ok(None) };
        let text: Box<RawValue> = ask!(receiving, target, "jobs.accept_messages($1::json)", batch.get());
        let routes = serde_path_to_error::deserialize(&mut Deserializer::from_str(text.get()))?;
        Ok(Some(Reply { text, routes }))
    }
}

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
