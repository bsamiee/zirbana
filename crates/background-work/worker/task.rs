use core::future;
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};
use std::{io, panic};

use futures::future::{BoxFuture, Either};
use futures::stream::{self, StreamExt as _};
use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
#[cfg(feature = "postgres")]
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};

use crate::WorkerError;
#[cfg(feature = "postgres")]
use crate::decisions::REST;
use crate::decisions::{Answered, Channel, Command, Event, Machine, Request};
use crate::memory::Memory;
use crate::messages::{self, Answer, Call, Complete, Envelope, Open, Poll, Queue, Source, Stop, Stream};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Queued {
    Send { send: messages::Send, reply: oneshot::Sender<String> },
    Dead { reply: oneshot::Sender<Vec<Envelope>> },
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
    fn run(&mut self, request: Request, now: Instant) -> BoxFuture<'static, Result<Answered, WorkerError>> {
        match (self, request) {
            (Self::Memory { memory, queued: _ }, Request::Lease { count }) => {
                let (envelopes, again) = memory.lease(count, now);
                Box::pin(future::ready(Ok(Answered::Leased { envelopes, again })))
            }
            (Self::Memory { memory, queued: _ }, Request::Renew { at, until: _, leases }) => Box::pin(future::ready(Ok(Answered::Renewed { at, statuses: memory.renew(leases, now) }))),
            (Self::Memory { memory, queued: _ }, Request::Settle { settlements }) => Box::pin(future::ready(Ok(Answered::Settled(memory.settle(settlements, now))))),
            (Self::Memory { memory, queued: _ }, Request::Fire { slot }) => {
                memory.fire(slot, now, Timestamp::now());
                Box::pin(future::ready(Ok(Answered::Fired { slot })))
            }
            (Self::Memory { memory: _, queued: _ }, Request::Release) => Box::pin(future::ready(Ok(Answered::Released))),
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Lease { count }) => {
                let postgres = postgres.clone();
                Box::pin(async move {
                    let envelopes = postgres.guarded(postgres.lease(count)).await?;
                    let again = envelopes.is_empty().then(|| Instant::now() + REST);
                    Ok(Answered::Leased { envelopes, again })
                })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Renew { at, until, leases }) => {
                let postgres = postgres.clone();
                let renewing = time::timeout_at(until, async move { postgres.guarded(postgres.renew(leases)).await });
                Box::pin(async move { Ok(Answered::Renewed { at, statuses: renewing.await.map_err(|Elapsed { .. }| WorkerError::Unrenewed)?? }) })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Settle { settlements }) => {
                let postgres = postgres.clone();
                Box::pin(async move { postgres.guarded(postgres.settle(settlements)).await.map(Answered::Settled) })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Fire { slot }) => {
                let postgres = postgres.clone();
                Box::pin(async move {
                    postgres.guarded(postgres.fire(slot)).await?;
                    Ok(Answered::Fired { slot })
                })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Release) => {
                let postgres = postgres.clone();
                Box::pin(async move {
                    postgres.guarded(postgres.release()).await?;
                    Ok(Answered::Released)
                })
            }
        }
    }

    fn journal(&mut self, delivery: Option<String>, call: Call, reply: oneshot::Sender<Result<messages::Reply, WorkerError>>, now: Instant) -> BoxFuture<'static, Event> {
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
        let drive = async move |(mut backend, mut state, mut requests, mut shutdowns, mut journals, mut pending, mut flight, wake): (
            Store,
            Machine,
            UnboundedReceiver<Event>,
            watch::Receiver<Option<Stop>>,
            JoinSet<Event>,
            VecDeque<Event>,
            Option<BoxFuture<'static, Result<Answered, WorkerError>>>,
            Option<Instant>,
        )| {
            let event = match pending.pop_front() {
                Some(event) => Some(event),
                None => {
                    let calling = flight.as_mut().map_or_else(|| Either::Left(future::pending()), Either::Right);
                    let sleeping = wake.map(time::sleep_until).map_or_else(|| Either::Left(future::pending()), Either::Right);
                    let resume = |failure: JoinError| panic::resume_unwind(failure.into_panic());
                    tokio::select! {
                        biased;
                        Ok(()) = shutdowns.changed() => shutdowns.borrow_and_update().map(Event::ShutdownAsked),
                        result = calling => {
                            drop(flight.take());
                            Some(Event::Answered { result })
                        }
                        ask = requests.recv() => Some(ask?),
                        Some(joined) = journals.join_next() => Some(joined.unwrap_or_else(resume)),
                        received = backend.received() => received,
                        () = sleeping => Some(Event::Tick { now: Instant::now(), wall: Timestamp::now() }),
                    }
                }
            };
            let commands = event.into_iter().flat_map(|event| {
                let now = Instant::now();
                state.tick(now, Timestamp::now());
                state.step(event).into_iter().map(move |command| (command, now))
            });
            let (flight, wake) = commands.into_iter().try_fold((flight, wake), |(flight, wake), (command, now)| match command {
                Command::Answer { reply, answer } => {
                    pending.extend(reply.send(answer).err().map(Event::Unread));
                    Some((flight, wake))
                }
                Command::Completed { reply, result } => {
                    drop(reply.send(result));
                    Some((flight, wake))
                }
                Command::Replied { reply, result } => {
                    drop(reply.send(result));
                    Some((flight, wake))
                }
                Command::Journal { delivery, call, reply } => {
                    drop(journals.spawn(backend.journal(delivery, call, reply, now)));
                    Some((flight, wake))
                }
                Command::Call(request) => Some((Some(backend.run(request, now)), wake)),
                Command::Wait { until } => Some((flight, until)),
                Command::Exit => None,
            })?;
            Some(((), (backend, state, requests, shutdowns, journals, pending, flight, wake)))
        };
        let task = handle.spawn(async move {
            let pending = VecDeque::from([Event::Tick { now: Instant::now(), wall: Timestamp::now() }]);
            stream::unfold((store, machine, asked, stopped, JoinSet::new(), pending, None, None), drive).collect::<()>().await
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

    pub async fn call(&self, call: Call) -> Result<messages::Reply, WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Event::Called { call, reply }));
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Err(WorkerError::Ended { source: None })).await,
        }
    }

    pub fn shutdown(&self, stop: Stop) { self.stops.send_if_modified(|asked| asked.replace(asked.unwrap_or(stop)).is_none()); }
}

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    queued: UnboundedSender<Queued>,
}

impl MemoryQueue {
    pub async fn send(&self, send: messages::Send) -> Result<String, WorkerError> { self.asked(|reply| Queued::Send { send, reply }).await }

    pub async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> { self.asked(|reply| Queued::Dead { reply }).await }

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
    #[cfg_attr(dylint_lib = "taraz", expect(interior_mutable_static, reason = "One runtime serves a process that has none"))]
    static RUNTIME: LazyLock<Result<Runtime, Arc<io::Error>>> = LazyLock::new(|| Builder::new_multi_thread().enable_all().build().map_err(Arc::new));
    match Handle::try_current() {
        Ok(current) => Ok(current),
        Err(_outside) => RUNTIME.as_ref().map(Runtime::handle).cloned().map_err(Arc::clone).map_err(|source| WorkerError::Runtime { source }),
    }
}
