use core::future;
use core::pin::Pin;
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};
use std::{io, panic};

use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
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
use crate::decisions::{Answered, Channel, Command, Event, Machine, Request, Responder};
use crate::memory::Memory;
use crate::messages::{self, Answer, Call, Complete, Envelope, Open, Poll, Queue, Source, Stop, Stream};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [TYPES] ---------------------------------------------------------------------------

type Flight = Pin<Box<dyn Future<Output = Result<Answered, WorkerError>> + Send>>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Ask {
    Poll { slots: u16, reply: Responder<Answer> },
    Unread { answer: Result<Answer, WorkerError> },
    Complete { complete: Complete, reply: Responder<()> },
    Call { call: Call, reply: Responder<messages::Reply> },
}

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
    fn run(&mut self, request: Request, now: Instant) -> Flight {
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
                let leasing = postgres.lease(count);
                Box::pin(async move {
                    let envelopes = leasing.await?;
                    let again = envelopes.is_empty().then(|| Instant::now() + REST);
                    Ok(Answered::Leased { envelopes, again })
                })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Renew { at, until, leases }) => {
                let renewing = time::timeout_at(until, postgres.renew(leases));
                Box::pin(async move { Ok(Answered::Renewed { at, statuses: renewing.await.map_err(|Elapsed { .. }| WorkerError::Unrenewed)?? }) })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Settle { settlements }) => {
                let settling = postgres.settle(settlements);
                Box::pin(async move { Ok(Answered::Settled(settling.await?)) })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Fire { slot }) => {
                let firing = postgres.fire(slot);
                Box::pin(async move {
                    firing.await?;
                    Ok(Answered::Fired { slot })
                })
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Request::Release) => {
                let releasing = postgres.release();
                Box::pin(async move {
                    releasing.await?;
                    Ok(Answered::Released)
                })
            }
        }
    }

    fn journal(&mut self, delivery: Option<String>, call: Call, reply: Responder<messages::Reply>, now: Instant) -> Pin<Box<dyn Future<Output = Event> + Send>> {
        match self {
            Self::Memory { memory, queued: _ } => Box::pin(future::ready(Event::Journaled { delivery, result: memory.journal(call, now), reply })),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => {
                let journaling = postgres.journal(call);
                Box::pin(async move { Event::Journaled { delivery, result: journaling.await, reply } })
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
        match joined {
            Ok(()) => ended,
            Err(source) => Err(WorkerError::Ended { source: Some(Arc::clone(source)) }),
        }
    }
}

#[derive(Debug)]
pub struct Worker {
    asks: UnboundedSender<Ask>,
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
        let (schedule, store) = match source {
            Source::Queue(queue) => (None, queue),
            Source::Schedule { cron, into } => (Some(cron), into),
            #[cfg(feature = "postgres")]
            Source::Stream(Stream::Postgres { url, name, app, worker, from }) => {
                let store = Store::Postgres(Postgres::stream(&url, name, format!("{app}/{worker}"), from, retry.attempts)?);
                return Ok(Opened::Postgres(Self::spawned(&handle, store, Machine::new(Channel::Stream, retry, timeout, None, Instant::now(), Timestamp::now()))));
            }
            #[cfg(not(feature = "postgres"))]
            Source::Stream(Stream::Postgres { url: _, name: _, app: _, worker: _, from: _ }) => return Err(WorkerError::Unbuilt),
        };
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
    }

    fn spawned(handle: &Handle, store: Store, machine: Machine) -> Self {
        let ((asks, asked), (stops, stopped)) = (mpsc::unbounded_channel(), watch::channel(None));
        Self { asks, stops, task: Spawned::new(handle.spawn(driven(store, machine, asked, stopped))) }
    }

    // --- [ASKS]

    pub async fn poll(&self, poll: Poll) -> Result<Answer, WorkerError> {
        let Poll { slots } = poll;
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Ask::Poll { slots, reply }));
        let mut answering = Answering { worker: self, answer };
        match (&mut answering.answer).await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Ok(Answer::Shutdown)).await,
        }
    }

    pub async fn complete(&self, complete: Complete) -> Result<(), WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Ask::Complete { complete, reply }));
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.task.ended(Err(WorkerError::Ended { source: None })).await,
        }
    }

    pub async fn call(&self, call: Call) -> Result<messages::Reply, WorkerError> {
        let (reply, answer) = oneshot::channel();
        drop(self.asks.send(Ask::Call { call, reply }));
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
            Ok(answer) => drop(self.worker.asks.send(Ask::Unread { answer })),
            Err(TryRecvError::Empty | TryRecvError::Closed) => {}
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn runtime() -> Result<Handle, WorkerError> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "One runtime serves a process that has none"))]
    static RUNTIME: LazyLock<Result<Runtime, Arc<io::Error>>> = LazyLock::new(|| Builder::new_multi_thread().enable_all().build().map_err(Arc::new));
    match Handle::try_current() {
        Ok(current) => Ok(current),
        Err(_outside) => RUNTIME.as_ref().map(|built| built.handle().clone()).map_err(|source| WorkerError::Runtime { source: Arc::clone(source) }),
    }
}

async fn driven(mut store: Store, mut machine: Machine, mut asks: UnboundedReceiver<Ask>, mut stops: watch::Receiver<Option<Stop>>) {
    let mut flight = None::<Flight>;
    let mut journals = JoinSet::new();
    let mut pending = VecDeque::from([Event::Tick { now: Instant::now(), wall: Timestamp::now() }]);
    let mut wake = None;
    loop {
        while let Some(event) = pending.pop_front() {
            let now = Instant::now();
            machine.tick(now, Timestamp::now());
            for command in machine.step(event) {
                match command {
                    Command::Answer { reply, answer } => pending.extend(reply.send(answer).err().map(|answer| Event::Unread { answer })),
                    Command::Completed { reply, result } => drop(reply.send(result)),
                    Command::Replied { reply, result } => drop(reply.send(result)),
                    Command::Journal { delivery, call, reply } => drop(journals.spawn(store.journal(delivery, call, reply, now))),
                    Command::Call(request) => flight = Some(store.run(request, now)),
                    Command::Wait { until } => wake = until,
                    Command::Exit => return,
                }
            }
        }
        let calling = async {
            match &mut flight {
                Some(answering) => answering.await,
                None => future::pending().await,
            }
        };
        let sleeping = async {
            match wake {
                Some(until) => time::sleep_until(until).await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            biased;
            Ok(()) = stops.changed() => {
                let asked = *stops.borrow_and_update();
                pending.extend(asked.map(|stop| Event::ShutdownAsked { stop }));
            }
            result = calling => {
                flight = None;
                pending.push_back(Event::Answered { result });
            }
            ask = asks.recv() => match ask {
                Some(Ask::Poll { slots, reply }) => pending.push_back(Event::Asked { slots, reply }),
                Some(Ask::Unread { answer }) => pending.push_back(Event::Unread { answer }),
                Some(Ask::Complete { complete, reply }) => pending.push_back(Event::Completed { complete, reply }),
                Some(Ask::Call { call, reply }) => pending.push_back(Event::Called { call, reply }),
                None => return,
            },
            Some(joined) = journals.join_next() => match joined {
                Ok(journaled) => pending.push_back(journaled),
                Err(failure) => panic::resume_unwind(failure.into_panic()),
            },
            received = store.received() => pending.extend(received),
            () = sleeping => pending.push_back(Event::Tick { now: Instant::now(), wall: Timestamp::now() }),
        }
    }
}
