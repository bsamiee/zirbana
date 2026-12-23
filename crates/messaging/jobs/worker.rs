use core::future;
use core::num::NonZero;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, PoisonError};

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc::{self, Sender};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Mutex, Notify, oneshot, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{self, Instant};
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument;

use crate::errors::{Code, Fault, StepFailure};
use crate::leases::{Answered, Command, Event, Machine, Request};
pub use crate::memory::stream::MemoryStream;
use crate::memory::{Memory, stream};
#[cfg(feature = "postgres")]
use crate::postgres::Consumer;
#[cfg(feature = "postgres")]
use crate::protocol::Lease;
use crate::protocol::{self, Answer, Call, Channel, Complete, DeadFilter, DeadLetter, Envelope, JobStatus, Outcome, Poll, PositiveDuration, Reason, Replay, Retry, Stop, StreamCommit, Waited};
use crate::schedule::Cron;

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub timeout: Option<PositiveDuration>,
    pub retry: Retry,
    pub version: Option<String>,
    pub schedule: Option<Cron>,
    pub lease: Option<PositiveDuration>,
    pub poll_interval: Option<PositiveDuration>,
    pub stream_commit: StreamCommit,
}

// --- [STORES] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Store {
    Memory {
        queue: MemoryQueue,
        changed: watch::Receiver<()>,
        version: Option<String>,
    },
    Stream {
        reader: stream::Consumer,
        changed: watch::Receiver<()>,
    },
    #[cfg(feature = "postgres")]
    Postgres {
        consumer: Consumer,
        changed: watch::Receiver<()>,
    },
}

impl Store {
    fn run(&self, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Answered, Fault>> {
        match self {
            Self::Memory { queue, version, .. } => {
                let answer = queue.change(|memory| match request {
                    Request::Lease { count, duration, attempts } => {
                        let (envelopes, again) = memory.lease(count, now, wall, duration, attempts, version.as_deref());
                        Answered::Leased { envelopes, again, deadline: None }
                    }
                    Request::Renew { at, leases, duration } => Answered::Renewed { at, statuses: memory.renew(leases, now, duration) },
                    Request::Settle { settlements } => Answered::Settled(memory.settle(settlements, now, wall)),
                    Request::Fire { slot } => {
                        memory.fire(slot, now, wall);
                        Answered::Fired { slot }
                    }
                    Request::Release => Answered::Released,
                });
                matches!(answer, Answered::Settled(_) | Answered::Fired { .. }).then(|| queue.changed.send_replace(()));
                Box::pin(future::ready(Ok(answer)))
            }
            Self::Stream { reader, .. } => Box::pin(future::ready(reader.run(request, wall))),
            #[cfg(feature = "postgres")]
            Self::Postgres { consumer, .. } => {
                let consumer = consumer.clone();
                Box::pin(async move { consumer.run(request).await })
            }
        }
    }

    fn journal(&self, call: Call, now: Instant) -> BoxFuture<'static, Result<protocol::Reply, Fault>> {
        match self {
            Self::Memory { queue, .. } => {
                let answer = queue.change(|memory| memory.journal(call, now));
                queue.changed.send_replace(());
                Box::pin(future::ready(answer))
            }
            Self::Stream { .. } => Box::pin(future::ready(Err(Fault::StreamOperation { operation: "record queue operations" }))),
            #[cfg(feature = "postgres")]
            Self::Postgres { consumer, .. } => {
                let consumer = consumer.clone();
                Box::pin(async move { consumer.journal(&call).await })
            }
        }
    }

    async fn changed(&mut self) {
        match self {
            Self::Memory { changed, .. } | Self::Stream { changed, .. } => drop(changed.changed().await),
            #[cfg(feature = "postgres")]
            Self::Postgres { changed, .. } => drop(changed.changed().await),
        }
    }
}

#[derive(Debug)]
pub struct Worker {
    asks: Sender<Event>,
    unread: Arc<Unread>,
    stops: watch::Sender<Option<Stop>>,
    ended: Shared<BoxFuture<'static, Result<(), Arc<JoinError>>>>,
    #[cfg(feature = "postgres")]
    postgres: Option<sqlx::PgPool>,
}

#[derive(Debug)]
pub struct Delivery<'worker, T> {
    worker: &'worker Worker,
    envelope: Envelope<T>,
    cancelled: watch::Receiver<Option<Reason>>,
    journal: Mutex<()>,
    released: AtomicBool,
    cooperative: AtomicBool,
}

impl<T> Delivery<'_, T> {
    pub const fn envelope(&self) -> &Envelope<T> { &self.envelope }

    pub async fn cancelled(&self) -> Reason {
        self.cooperative.store(true, Ordering::Relaxed);
        let mut shutdown = self.worker.stops.subscribe();
        tokio::select! {
            biased;
            reason = cancellation_reason(self.cancelled.clone()) => reason,
            _ = shutdown.wait_for(Option::is_some) => Reason::Shutdown,
        }
    }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> uuid::Uuid { crate::leases::key(&self.envelope.lease.id, name) }

    pub async fn step<R: serde::Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce() -> Result<R, E>) -> Result<R, StepFailure<E>> {
        let _journal = self.journal.lock().await;
        match self.record_step(name, None).await? {
            Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(Fault::from)?),
            None => {
                let result = effect().await.map_err(StepFailure::Effect)?;
                let recorded = serde_json::value::to_raw_value(&result).map_err(Fault::from)?;
                self.record_step(name, Some(recorded)).await?;
                Ok(result)
            }
        }
    }

    pub async fn sleep(&self, duration: PositiveDuration) -> Result<bool, Fault> {
        let _journal = self.journal.lock().await;
        let lease = &self.envelope.lease;
        match self.worker.call(Call::Sleep { id: lease.id.clone(), delivery: lease.delivery.clone(), duration }).await? {
            protocol::Reply::Sleep(ready) => {
                (!ready).then(|| self.released.store(true, Ordering::Relaxed));
                Ok(ready)
            }
            _ => Err(Fault::UnexpectedReply),
        }
    }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<Waited>, Fault> {
        let _journal = self.journal.lock().await;
        let lease = &self.envelope.lease;
        match self.worker.call(Call::Wait { id: lease.id.clone(), delivery: lease.delivery.clone(), name: name.to_owned(), timeout }).await? {
            protocol::Reply::Wait(ready) => {
                ready.is_none().then(|| self.released.store(true, Ordering::Relaxed));
                Ok(ready)
            }
            _ => Err(Fault::UnexpectedReply),
        }
    }

    #[cfg(feature = "postgres")]
    pub async fn step_in<R: serde::Serialize + DeserializeOwned, E>(
        &self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        name: &str,
        effect: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<R, E>,
    ) -> Result<R, StepFailure<E>> {
        let _journal = self.journal.lock().await;
        let (lease, _) = self.postgres_lease()?;
        let result = crate::postgres::step(transaction, lease, name, effect).await;
        match &result {
            Err(StepFailure::Worker(error)) => drop(self.worker.asks.send(Event::DirectFault { lease: lease.clone(), error: error.clone() }).await),
            Ok(_) | Err(StepFailure::Effect(_)) => {}
        }
        result
    }

    #[cfg(feature = "postgres")]
    pub async fn complete_with<E>(&self, effect: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<(), E>) -> Result<(), StepFailure<E>> {
        let _journal = self.journal.lock().await;
        let (lease, pool) = self.postgres_lease()?;
        let mut transaction = pool.begin().await.map_err(Fault::from)?;
        let required = match crate::postgres::fence_completion(&mut transaction, lease).await {
            Ok(required) => required,
            Err(error) => {
                drop(transaction);
                drop(self.worker.asks.send(Event::DirectFault { lease: lease.clone(), error: error.clone() }).await);
                return Err(error.into());
            }
        };
        if required {
            effect(&mut transaction).await.map_err(StepFailure::Effect)?;
        }
        let owner = Arc::new(());
        let evidence = Arc::downgrade(&owner);
        let active = CommitGuard { owner: Some(owner), ready: &self.worker.unread.ready };
        let (answer, receipt) = oneshot::channel();
        self.worker.asks.send(Event::Committing { lease: lease.clone(), owner: evidence, answer }).await.map_err(|_| Fault::Ended { source: None })?;
        receipt.await.map_err(|_| Fault::Ended { source: None })??;
        self.released.store(true, Ordering::Relaxed);
        let committed = crate::postgres::commit(transaction).await;
        drop(active);
        Ok(committed?)
    }

    #[cfg(feature = "postgres")]
    fn postgres_lease(&self) -> Result<(&Lease, &sqlx::PgPool), Fault> {
        self.worker
            .postgres
            .as_ref()
            .filter(|_| self.envelope.position.is_none())
            .map(|pool| (&self.envelope.lease, pool))
            .ok_or(Fault::StreamOperation { operation: "record transactional queue work" })
    }

    async fn record_step(&self, name: &str, result: Option<Box<serde_json::value::RawValue>>) -> Result<Option<Box<serde_json::value::RawValue>>, Fault> {
        let lease = &self.envelope.lease;
        match self.worker.call(Call::Step { id: lease.id.clone(), delivery: lease.delivery.clone(), name: name.to_owned(), result }).await? {
            protocol::Reply::Step { result } => Ok(result),
            _ => Err(Fault::UnexpectedReply),
        }
    }
}

impl Worker {
    pub(crate) fn spawn(store: Store, channel: Channel, config: Config) -> Self {
        #[cfg(feature = "postgres")]
        let postgres = match &store {
            Store::Postgres { consumer, .. } => Some(consumer.pool().clone()),
            Store::Memory { .. } | Store::Stream { .. } => None,
        };
        let machine = Machine::new(channel, config, Instant::now(), Timestamp::now());
        let ((asks, asked), (stops, stopped)) = (mpsc::channel(256), watch::channel(None));
        let unread = Arc::<Unread>::default();
        let inbox = Arc::clone(&unread);
        let task = tokio::spawn(async move {
            let (mut backend, mut state, mut requests, mut shutdowns) = (store, machine, asked, stopped);
            let mut journals = JoinSet::new();
            let mut pending = VecDeque::from([Event::Tick]);
            let mut flights = FuturesUnordered::new();
            let mut wake = None;
            let mut sleeping = core::pin::pin!(time::sleep_until(Instant::now()));
            'drive: loop {
                let stop_request = shutdowns.has_changed().unwrap_or(false).then(|| shutdowns.borrow_and_update().map(Event::ShutdownAsked)).flatten();
                let event = match stop_request.or_else(|| pending.pop_front()).or_else(|| inbox.pop()) {
                    Some(event) => Some(event),
                    None => {
                        let resume = |failure: JoinError| std::panic::resume_unwind(failure.into_panic());
                        tokio::select! {
                            Ok(()) = shutdowns.changed() => shutdowns.borrow_and_update().map(Event::ShutdownAsked),
                            Some((lane, result)) = flights.next() => Some(Event::Answered { lane, result }),
                            () = inbox.ready.notified() => Some(inbox.pop().unwrap_or(Event::Tick)),
                            ask = requests.recv() => match ask { Some(event) => Some(event), None => break },
                            Some(joined) = journals.join_next() => Some(joined.unwrap_or_else(resume)),
                            () = backend.changed() => Some(Event::Sent),
                            () = &mut sleeping, if wake.is_some() => {
                                wake = None;
                                Some(Event::Tick)
                            },
                        }
                    }
                };
                let (now, wall) = (Instant::now(), Timestamp::now());
                for command in event.into_iter().flat_map(|event| state.step(event, now, wall)) {
                    match command {
                        Command::Answer { reply, answer } => pending.extend(reply.send(answer).err().map(Event::Unread)),
                        Command::Completed { reply, result } => drop(reply.send(result)),
                        Command::Replied { reply, result } => drop(reply.send(result)),
                        Command::Journal { delivery, call, reply } => {
                            let effect = backend.journal(call, now);
                            drop(journals.spawn(async move { Event::Journaled { delivery, result: effect.await, reply } }));
                        }
                        Command::Call(request) => {
                            let lane = request.lane();
                            let effect = backend.run(request, now, wall);
                            flights.push(async move { (lane, effect.await) });
                        }
                        Command::Wait { until } => {
                            until.filter(|&next| wake != Some(next)).into_iter().for_each(|next| sleeping.as_mut().reset(next));
                            wake = until;
                        }
                        Command::Exit => break 'drive,
                    }
                }
            }
        });
        Self {
            asks,
            unread,
            stops,
            ended: AbortOnDropHandle::new(task).map(|joined| joined.map_err(Arc::new)).boxed().shared(),
            #[cfg(feature = "postgres")]
            postgres,
        }
    }

    async fn ended<T>(&self, result: Result<T, Fault>) -> Result<T, Fault> { self.ended.clone().await.map_err(|source| Fault::Ended { source: Some(source) }).and(result) }

    // --- [ASKS]

    pub async fn poll(&self, poll: Poll) -> Result<Answer, Fault> {
        let Poll { slots } = poll;
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Asked { slots, reply }).await);
        let mut answering = Answering { worker: self, answer };
        match (&mut answering.answer).await {
            Ok(answered) => answered,
            Err(_ended) => self.ended(Ok(Answer::Shutdown)).await,
        }
    }

    pub async fn complete(&self, complete: Complete) -> Result<(), Fault> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Completed { complete, reply }).await);
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.ended(Err(Fault::Ended { source: None })).await,
        }
    }

    pub async fn call(&self, call: Call) -> Result<protocol::Reply, Fault> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Called { call, reply }).await);
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.ended(Err(Fault::Ended { source: None })).await,
        }
    }

    pub fn shutdown(&self, stop: Stop) { self.stops.send_if_modified(|asked| asked.replace(asked.unwrap_or(stop)).is_none()); }

    pub async fn close(self, stop: Stop) -> Result<(), Fault> {
        self.shutdown(stop);
        let mut failure = None;
        loop {
            match self.poll(Poll { slots: 0 }).await {
                Ok(Answer::Shutdown) => return self.ended(failure.map_or(Ok(()), Err)).await,
                Ok(Answer::Cancel(_) | Answer::Work(_)) => {}
                Err(error) => {
                    if self.asks.is_closed() {
                        return Err(failure.unwrap_or(error));
                    }
                    failure.get_or_insert(error);
                }
            }
        }
    }

    pub async fn run<T: DeserializeOwned>(
        self,
        slots: NonZero<u16>,
        grace: Stop,
        stop: impl Future<Output = ()>,
        handle: impl AsyncFn(&Delivery<'_, Result<T, serde_path_to_error::Error<serde_json::Error>>>) -> Outcome,
    ) -> Result<(), Fault> {
        let worker = &self;
        let mut stop = core::pin::pin!(stop);
        let mut handlers = FuturesUnordered::new();
        let mut cancellation = BTreeMap::<String, watch::Sender<Option<Reason>>>::new();
        let mut failure = None;
        let mut stopping = false;
        let settlement_fault = |settled: Result<(), Fault>, shutting_down: bool| {
            settled.err().filter(|error| error.code() != Some(Code::Lapsed) && !(shutting_down && matches!(error, Fault::Ended { source: None })))
        };
        let dispatched = |envelope: Envelope, cancelled: watch::Receiver<Option<Reason>>| {
            let handle = &handle;
            async move {
                let delivery = Delivery {
                    worker,
                    envelope: envelope.into_decoded(),
                    cancelled: cancelled.clone(),
                    journal: Mutex::new(()),
                    released: AtomicBool::new(false),
                    cooperative: AtomicBool::new(false),
                };
                let lease = &delivery.envelope.lease;
                let span = tracing::info_span!(
                    "process work",
                    messaging.message.id = %lease.id,
                    messaging.delivery.attempt = lease.attempt.get(),
                    delivery = %lease.delivery,
                    position = delivery.envelope.position,
                );
                let handled = AssertUnwindSafe(async { handle(&delivery).await }).catch_unwind().instrument(span);
                let mut handled = core::pin::pin!(handled);
                let completed = |result: Result<Outcome, Box<dyn core::any::Any + Send>>| {
                    result.unwrap_or_else(|panic| {
                        let message = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
                        tracing::error!(job = %lease.id, delivery = %lease.delivery, ?message, "Worker handler panicked");
                        Outcome::Failed
                    })
                };
                let mut hard_stop = cancelled.clone();
                let result = tokio::select! {
                    biased;
                    result = &mut handled => Some(completed(result)),
                    reason = cancellation_reason(cancelled) => match reason {
                        Reason::Timeout if delivery.cooperative.load(Ordering::Relaxed) => tokio::select! {
                            result = time::timeout(grace.grace.get(), handled) => Some(result.map_or(Outcome::Retry { delay: None }, completed)),
                            _ = hard_stop.wait_for(|reason_update| matches!(reason_update, Some(Reason::Shutdown | Reason::Lost))) => None,
                        },
                        Reason::Timeout => Some(Outcome::Retry { delay: None }),
                        Reason::Shutdown | Reason::Lost => None,
                    },
                };
                let settled = match result {
                    Some(outcome) if !delivery.released.load(Ordering::Relaxed) =>
                        worker.complete(lease.completion(outcome)).await.inspect(|()| tracing::debug!(job = %lease.id, ?outcome, "Work settled")),
                    Some(_) | None => Ok(()),
                };
                (lease.delivery.clone(), settled)
            }
        };
        let mut polling = None;
        let mut requested = 0;
        loop {
            let available = slots.get().saturating_sub(u16::try_from(handlers.len()).unwrap_or(u16::MAX));
            let capacity = available * u16::from(!stopping);
            if (requested == 0 && capacity > 0) || (stopping && requested > 0) {
                polling = None;
            }
            let poll = polling.get_or_insert_with(|| {
                requested = capacity;
                Box::pin(worker.poll(Poll { slots: capacity }))
            });
            let fault = tokio::select! {
                biased;
                () = &mut stop, if !stopping => {
                    stopping = true;
                    worker.shutdown(grace);
                    None
                }
                Some((delivery, settled)) = handlers.next() => {
                    cancellation.remove(&delivery);
                    settlement_fault(settled, stopping)
                }
                polled = poll => {
                    polling = None;
                    match polled {
                        Ok(Answer::Work(envelope)) => {
                            let (cancel, cancelled) = watch::channel(None);
                            cancellation.insert(envelope.lease.delivery.clone(), cancel);
                            handlers.push(dispatched(envelope, cancelled));
                            None
                        }
                        Ok(Answer::Cancel(cancel)) => {
                            cancellation.get(&cancel.lease.delivery).into_iter().for_each(|waiting| {
                                waiting.send_replace(Some(cancel.reason));
                            });
                            None
                        }
                        Ok(Answer::Shutdown) => break,
                        Err(error) => {
                            if worker.asks.is_closed() {
                                return Err(error);
                            }
                            Some(error)
                        }
                    }
                },
            };
            fault.into_iter().for_each(|error| {
                failure.get_or_insert(error);
                stopping = true;
                worker.shutdown(grace);
            });
        }
        drop(cancellation);
        let result = handlers.fold(failure, async |prior, (_, outcome)| prior.or_else(|| settlement_fault(outcome, true))).await;
        worker.ended(result.map_or(Ok(()), Err)).await
    }
}

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    state: Arc<std::sync::Mutex<Memory>>,
    changed: watch::Sender<()>,
}

impl MemoryQueue {
    #[must_use]
    pub fn new(retention: PositiveDuration) -> Self { Self { state: Arc::new(std::sync::Mutex::new(Memory::new(retention))), changed: watch::Sender::new(()) } }

    #[must_use]
    pub fn worker(&self, config: Config) -> Worker { Worker::spawn(Store::Memory { queue: self.clone(), changed: self.changed.subscribe(), version: config.version.clone() }, Channel::Queue, config) }

    #[must_use]
    pub fn send(&self, message: protocol::Send) -> String {
        let id = self.change(|memory| memory.send(message, Instant::now(), Timestamp::now()));
        self.changed.send_replace(());
        id
    }

    pub fn emit(&self, name: String, payload: &impl serde::Serialize) -> Result<usize, Fault> {
        let payload = serde_json::value::to_raw_value(payload)?;
        let woken = self.change(|memory| memory.emit(name, payload, Instant::now()));
        self.changed.send_replace(());
        Ok(woken)
    }

    pub fn dead(&self, filter: impl Into<DeadFilter>) -> Vec<DeadLetter> { self.change(|memory| memory.dead(Instant::now(), &filter.into())) }

    #[must_use]
    pub fn status(&self, id: &str) -> Option<JobStatus> { self.change(|memory| memory.status(id, Instant::now())) }

    #[must_use]
    pub fn cancel(&self, id: &str) -> bool {
        let cancelled = self.change(|memory| memory.cancel(id, Instant::now(), Timestamp::now()));
        cancelled.then(|| self.changed.send_replace(()));
        cancelled
    }

    #[must_use]
    pub fn discard_dead(&self, id: &str) -> bool { self.change(|memory| memory.discard_dead(id)) }

    pub fn pause(&self, paused: bool) {
        self.change(|memory| memory.pause(paused));
        self.changed.send_replace(());
    }

    #[must_use]
    pub fn replay(&self, id: &str) -> Replay {
        let replayed = self.change(|memory| memory.replay(id, Instant::now()));
        (replayed == Replay::Queued).then(|| self.changed.send_replace(()));
        replayed
    }

    pub fn rebind_version(&self, version: String) {
        self.change(|memory| memory.rebind_version(version));
        self.changed.send_replace(());
    }

    #[must_use]
    pub fn observe(&self) -> crate::observation::Snapshot {
        let (now, at) = (Instant::now(), Timestamp::now());
        let queue = self.change(|memory| memory.observe(now));
        crate::observation::Snapshot { at, queues: vec![queue], readers: Vec::new(), outboxes: Vec::new() }
    }

    fn change<T>(&self, change: impl FnOnce(&mut Memory) -> T) -> T { change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner)) }
}

struct Answering<'worker> {
    worker: &'worker Worker,
    answer: oneshot::Receiver<Result<Answer, Fault>>,
}

#[derive(Debug, Default)]
struct Unread {
    answers: std::sync::Mutex<VecDeque<Result<Answer, Fault>>>,
    ready: Notify,
}

impl Unread {
    fn pop(&self) -> Option<Event> { self.answers.lock().unwrap_or_else(PoisonError::into_inner).pop_front().map(Event::Unread) }
}

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.answer.close();
        match self.answer.try_recv() {
            Ok(answer) => {
                let unread = &self.worker.unread;
                unread.answers.lock().unwrap_or_else(PoisonError::into_inner).push_back(answer);
                unread.ready.notify_one();
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => {}
        }
    }
}

#[cfg(feature = "postgres")]
struct CommitGuard<'worker> {
    owner: Option<Arc<()>>,
    ready: &'worker Notify,
}

#[cfg(feature = "postgres")]
impl Drop for CommitGuard<'_> {
    fn drop(&mut self) {
        drop(self.owner.take());
        self.ready.notify_one();
    }
}

async fn cancellation_reason(mut receiver: watch::Receiver<Option<Reason>>) -> Reason { receiver.wait_for(Option::is_some).await.map_or(Reason::Lost, |reason| reason.unwrap_or(Reason::Lost)) }
