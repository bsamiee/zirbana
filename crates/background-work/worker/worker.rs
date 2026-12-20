use core::future;
use core::num::NonZero;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, LazyLock};
use std::{io, panic};

use futures::future::{BoxFuture, Either};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{self, Instant};

use crate::error::{Code, WorkerError};
use crate::leases::{Answered, Command, Event, Machine, Request};
use crate::memory::Memory;
use crate::protocol::{self, Answer, Channel, Call, Complete, Envelope, Open, Outcome, Poll, Queue, Reason, Replay, Source, Stop, Stream};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Queued {
    Send { send: protocol::Send, reply: oneshot::Sender<String> },
    Dead { reply: oneshot::Sender<Vec<Envelope>> },
    Replay { id: String, reply: oneshot::Sender<Replay> },
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
enum Store {
    Memory {
        memory: Memory,
        queued: UnboundedReceiver<Queued>,
    },
    #[cfg(feature = "postgres")]
    Postgres(Postgres),
}

impl Store {
    fn run(&mut self, request: Request, now: Instant, wall: Timestamp) -> BoxFuture<'static, Result<Answered, WorkerError>> {
        match (self, request) {
            (Self::Memory { memory, queued: _ }, Request::Lease { count, .. }) => {
                let (envelopes, again) = memory.lease(count, now);
                Box::pin(future::ready(Ok(Answered::Leased { envelopes, again })))
            }
            (Self::Memory { memory, queued: _ }, Request::Renew { at, leases, .. }) => Box::pin(future::ready(Ok(Answered::Renewed { at, statuses: memory.renew(leases, now) }))),
            (Self::Memory { memory, queued: _ }, Request::Settle { settlements, .. }) => Box::pin(future::ready(Ok(Answered::Settled(memory.settle(settlements, now))))),
            (Self::Memory { memory, queued: _ }, Request::Fire { slot, .. }) => {
                memory.fire(slot, now, wall);
                Box::pin(future::ready(Ok(Answered::Fired { slot })))
            }
            (Self::Memory { memory: _, queued: _ }, Request::Release) => Box::pin(future::ready(Ok(Answered::Released))),
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), request) => {
                let postgres = postgres.clone();
                Box::pin(async move { postgres.run(request).await })
            }
        }
    }

    fn journal(&mut self, delivery: Option<String>, call: Call, reply: oneshot::Sender<Result<protocol::Reply, WorkerError>>, now: Instant) -> BoxFuture<'static, Event> {
        match self {
            Self::Memory { memory, queued: _ } => Box::pin(future::ready(Event::Journaled { delivery, result: memory.journal(call, now), reply })),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => {
                let postgres = postgres.clone();
                Box::pin(async move { Event::Journaled { delivery, result: postgres.journal(call).await, reply } })
            }
        }
    }

    async fn received(&mut self) -> Option<Event> {
        match self {
            Self::Memory { memory, queued } => match queued.recv().await {
                Some(Queued::Send { send, reply }) => {
                    drop(reply.send(memory.send(send, Instant::now(), Timestamp::now())));
                    Some(Event::Sent)
                }
                Some(Queued::Dead { reply }) => {
                    drop(reply.send(memory.dead(Instant::now())));
                    None
                }
                Some(Queued::Replay { id, reply }) => {
                    let replayed = memory.replay(&id, Instant::now());
                    match reply.send(replayed) {
                        Ok(()) | Err(_) => {}
                    }
                    (replayed == Replay::Queued).then_some(Event::Sent)
                }
                None => future::pending().await,
            },
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => future::pending().await,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Spawned {
    task: Mutex<JoinHandle<()>>,
    joined: OnceCell<Result<(), Arc<JoinError>>>,
}

impl Drop for Spawned {
    fn drop(&mut self) { self.task.get_mut().abort(); }
}

impl Spawned {
    pub(crate) fn new(task: JoinHandle<()>) -> Self { Self { task: Mutex::new(task), joined: OnceCell::new() } }

    pub(crate) async fn ended<T>(&self, ended: Result<T, WorkerError>) -> Result<T, WorkerError> {
        let joined = self.joined.get_or_init(async || (&mut *self.task.lock().await).await.map_err(Arc::new)).await;
        joined.clone().map_err(|source| WorkerError::Ended { source: Some(source) }).and(ended)
    }
}

#[derive(Debug)]
pub struct Worker {
    asks: UnboundedSender<Event>,
    stops: watch::Sender<Option<Stop>>,
    task: Spawned,
}

#[derive(Debug)]
pub struct Delivery<'worker, T> {
    worker: &'worker Worker,
    envelope: Envelope<T>,
}

impl<T> Delivery<'_, T> {
    pub fn envelope(&self) -> &Envelope<T> { &self.envelope }

    pub async fn finish(self, outcome: Outcome) -> Result<(), WorkerError> {
        self.worker.complete(self.envelope.lease.completion(outcome)).await
    }

    pub async fn step(&self, name: String, result: Option<Box<serde_json::value::RawValue>>) -> Result<protocol::Reply, WorkerError> {
        let lease = &self.envelope.lease;
        self.worker.call(Call::Step { id: lease.id.clone(), delivery: lease.delivery.clone(), name, result }).await
    }

    pub async fn sleep(&self, duration: protocol::PositiveDuration) -> Result<protocol::Reply, WorkerError> {
        let lease = &self.envelope.lease;
        self.worker.call(Call::Sleep { id: lease.id.clone(), delivery: lease.delivery.clone(), duration }).await
    }

    pub async fn wait(&self, name: String, timeout: protocol::PositiveDuration) -> Result<protocol::Reply, WorkerError> {
        let lease = &self.envelope.lease;
        self.worker.call(Call::Wait { id: lease.id.clone(), delivery: lease.delivery.clone(), name, timeout }).await
    }
}

impl Worker {
    // --- [OPEN]

    #[cfg_attr(not(feature = "postgres"), expect(unused_variables, reason = "The PostgreSQL store alone binds a run's journal to the code version it started under"))]
    pub fn open(open: Open) -> Result<Opened, WorkerError> {
        let handle = runtime()?;
        let _entered = handle.enter();
        let Open { source, timeout, retry, version } = open;
        let queue = |store, schedule| {
            let machine = Machine::new(Channel::Queue, retry, timeout, schedule, Instant::now(), Timestamp::now());
            match store {
                Queue::Memory { retention } => {
                    let (queued, received) = mpsc::unbounded_channel();
                    let memory = Store::Memory { memory: Memory::new(retry.attempts, retention), queued: received };
                    Ok(Opened::Memory(Self::spawned(&handle, memory, machine), MemoryQueue { queued }))
                }
                #[cfg(feature = "postgres")]
                Queue::Postgres { url, name } => Ok(Opened::Postgres(Self::spawned(&handle, Store::Postgres(Postgres::queue(&url, name, retry.attempts, version)?), machine))),
                #[cfg(not(feature = "postgres"))]
                Queue::Postgres { url: _, name: _ } => Err(WorkerError::Unbuilt),
            }
        };
        match source {
            Source::Queue(store) => queue(store, None),
            Source::Schedule { cron, into } => queue(into, Some(cron)),
            #[cfg(feature = "postgres")]
            Source::Stream(Stream::Postgres { url, name, app, worker, from }) => {
                let store = Store::Postgres(Postgres::stream(&url, name, format!("{app}/{worker}"), from, retry.attempts)?);
                Ok(Opened::Postgres(Self::spawned(&handle, store, Machine::new(Channel::Stream, retry, timeout, None, Instant::now(), Timestamp::now()))))
            }
            #[cfg(not(feature = "postgres"))]
            Source::Stream(Stream::Postgres { url: _, name: _, app: _, worker: _, from: _ }) => Err(WorkerError::Unbuilt),
        }
    }

    fn spawned(handle: &Handle, store: Store, machine: Machine) -> Self {
        let ((asks, asked), (stops, stopped)) = (mpsc::unbounded_channel(), watch::channel(None));
        let task = handle.spawn(async move {
            let (mut backend, mut state, mut requests, mut shutdowns) = (store, machine, asked, stopped);
            let mut journals = JoinSet::new();
            let mut pending = VecDeque::from([Event::Tick]);
            let mut flight: Option<BoxFuture<'static, Result<Answered, WorkerError>>> = None;
            let mut wake = None;
            'drive: loop {
                let stopped = shutdowns.has_changed().unwrap_or(false).then(|| shutdowns.borrow_and_update().map(Event::ShutdownAsked)).flatten();
                let event = match stopped.or_else(|| pending.pop_front()) {
                    Some(event) => Some(event),
                    None => {
                        let calling = flight.as_mut().map_or_else(|| Either::Left(future::pending()), Either::Right);
                        let sleeping = wake.map(time::sleep_until).map_or_else(|| Either::Left(future::pending()), Either::Right);
                        let resume = |failure: JoinError| panic::resume_unwind(failure.into_panic());
                        tokio::select! {
                            Ok(()) = shutdowns.changed() => shutdowns.borrow_and_update().map(Event::ShutdownAsked),
                            result = calling => {
                                drop(flight.take());
                                Some(Event::Answered { result })
                            }
                            ask = requests.recv() => match ask { Some(event) => Some(event), None => break },
                            Some(joined) = journals.join_next() => Some(joined.unwrap_or_else(resume)),
                            received = backend.received() => received,
                            () = sleeping => Some(Event::Tick),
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
                            drop(journals.spawn(backend.journal(delivery, call, reply, now)));
                        }
                        Command::Call(request) => flight = Some(backend.run(request, now, wall)),
                        Command::Wait { until } => wake = until,
                        Command::Exit => break 'drive,
                    }
                }
            }
        });
        Self { asks, stops, task: Spawned::new(task) }
    }

    // --- [ASKS]

    pub async fn poll(&self, poll: Poll) -> Result<Answer, WorkerError> {
        let Poll { slots } = poll;
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Asked { slots, reply }));
        let mut answering = Answering { worker: self, answer };
        match (&mut answering.answer).await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Ok(Answer::Shutdown)).await,
        }
    }

    pub async fn complete(&self, complete: Complete) -> Result<(), WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Completed { complete, reply }));
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Err(WorkerError::Ended { source: None })).await,
        }
    }

    pub async fn call(&self, call: Call) -> Result<protocol::Reply, WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Called { call, reply }));
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Err(WorkerError::Ended { source: None })).await,
        }
    }

    pub fn shutdown(&self, stop: Stop) { self.stops.send_if_modified(|asked| asked.replace(asked.unwrap_or(stop)).is_none()); }

    pub async fn run<T: DeserializeOwned>(
        self,
        slots: NonZero<u16>,
        grace: Stop,
        stop: impl Future<Output = ()>,
        handle: impl AsyncFn(&Delivery<'_, serde_json::Result<T>>) -> Outcome,
    ) -> Result<(), WorkerError> {
        let worker = &self;
        let mut stop = core::pin::pin!(stop);
        let mut handlers = FuturesUnordered::new();
        let mut cancellation = BTreeMap::<String, oneshot::Sender<Reason>>::new();
        let mut failure = None;
        let mut stopping = false;
        let dispatched = |envelope: Envelope, cancelled: oneshot::Receiver<Reason>| {
            let handle = &handle;
            async move {
                let delivery = Delivery { worker, envelope: envelope.into_decoded() };
                let identity = delivery.envelope.lease.delivery.clone();
                let outcome = tokio::select! {
                    biased;
                    stopped = cancelled => match stopped {
                        Ok(Reason::Timeout) => Some(Outcome::Retry { delay: None }),
                        Ok(Reason::Shutdown | Reason::Lost) | Err(_) => None,
                    },
                    handled = handle(&delivery) => Some(handled),
                };
                let result = match outcome {
                    Some(outcome) => delivery.finish(outcome).await,
                    None => Ok(()),
                };
                (identity, result)
            }
        };
        loop {
            let available = slots.get().saturating_sub(u16::try_from(handlers.len()).unwrap_or(u16::MAX));
            let poll = Poll { slots: available * u16::from(!stopping) };
            let fault = tokio::select! {
                biased;
                () = &mut stop, if !stopping => {
                    stopping = true;
                    worker.shutdown(grace);
                    None
                }
                Some((delivery, settled)) = handlers.next() => {
                    cancellation.remove(&delivery);
                    let settled: Result<(), WorkerError> = settled;
                    settled.err().filter(|error| error.code() != Some(Code::Lapsed))
                }
                polled = worker.poll(poll) => match polled {
                    Ok(Answer::Work(envelope)) => {
                        let (cancel, cancelled) = oneshot::channel();
                        cancellation.insert(envelope.lease.delivery.clone(), cancel);
                        handlers.push(dispatched(envelope, cancelled));
                        None
                    }
                    Ok(Answer::Cancel(cancel)) => {
                        cancellation.remove(&cancel.lease.delivery).into_iter().for_each(|waiting| match waiting.send(cancel.reason) {
                            Ok(()) | Err(_) => {}
                        });
                        None
                    }
                    Ok(Answer::Shutdown) => break,
                    Err(error) => {
                        match worker.asks.is_closed() {
                            true => return Err(error),
                            false => Some(error),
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
        let result = handlers.fold(failure, async |prior, (_, outcome)| {
            prior.or_else(|| outcome.err().filter(|error| error.code() != Some(Code::Lapsed)))
        }).await;
        worker.task.ended(result.map_or(Ok(()), Err)).await
    }
}

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    queued: UnboundedSender<Queued>,
}

impl MemoryQueue {
    pub async fn send(&self, send: protocol::Send) -> Result<String, WorkerError> { self.asked(|reply| Queued::Send { send, reply }).await }

    pub async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> { self.asked(|reply| Queued::Dead { reply }).await }

    pub async fn replay(&self, id: String) -> Result<Replay, WorkerError> { self.asked(|reply| Queued::Replay { id, reply }).await }

    async fn asked<T>(&self, asking: impl FnOnce(oneshot::Sender<T>) -> Queued) -> Result<T, WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.queued.send(asking(reply)));
        answer.await.map_err(|_ended| WorkerError::Ended { source: None })
    }
}

#[derive(Debug)]
pub enum Opened {
    Memory(Worker, MemoryQueue),
    Postgres(Worker),
}

struct Answering<'worker> {
    worker: &'worker Worker,
    answer: oneshot::Receiver<Result<Answer, WorkerError>>,
}

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.answer.close();
        match self.answer.try_recv() {
            Ok(answer) => Some(Event::Unread(answer)),
            Err(TryRecvError::Empty | TryRecvError::Closed) => None,
        }
        .into_iter()
        .for_each(|event| match self.worker.asks.send(event) {
            Ok(()) | Err(SendError(_)) => {}
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn runtime() -> Result<Handle, WorkerError> {
    static RUNTIME: LazyLock<Result<Runtime, Arc<io::Error>>> = LazyLock::new(|| Builder::new_multi_thread().enable_all().build().map_err(Arc::new));
    match Handle::try_current() {
        Ok(current) => Ok(current),
        Err(_outside) => RUNTIME.as_ref().map(Runtime::handle).cloned().map_err(Arc::clone).map_err(|source| WorkerError::Runtime { source }),
    }
}
