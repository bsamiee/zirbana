use core::future;
use core::pin::Pin;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, LazyLock};

use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{self, Instant};

#[cfg(feature = "postgres")]
use crate::decisions::REST;
use crate::decisions::{Answered, Command, Event, Machine, Reading, Replies};
use crate::error::WorkerError;
use crate::memory::Memory;
use crate::messages::{self, Answer, Call, Complete, Envelope, Open, Poll, Queue, Source, Stop, Stream};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [TYPES] ---------------------------------------------------------------------------

type Reply<T> = oneshot::Sender<Result<T, WorkerError>>;

type Flight = Pin<Box<dyn Future<Output = Result<Answered, WorkerError>> + Send>>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
struct Channels;

impl Replies for Channels {
    type Call = Reply<messages::Reply>;
    type Complete = Reply<()>;
    type Poll = Reply<Answer>;

    fn open(poll: &Self::Poll) -> bool { !poll.is_closed() }
}

#[derive(Debug)]
enum Ask {
    Poll { slots: u16, reply: Reply<Answer> },
    Unread { answer: Result<Answer, WorkerError> },
    Complete { complete: Complete, reply: Reply<()> },
    Call { call: Call, reply: Reply<messages::Reply> },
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
    fn run(&mut self, command: Command<Channels>, now: Instant) -> Result<Flight, Command<Channels>> {
        match (self, command) {
            (Self::Memory { memory, queued: _ }, Command::Lease { count }) => {
                let (envelopes, again) = memory.lease(count, now);
                Ok(Box::pin(future::ready(Ok(Answered::Leased { envelopes, again }))))
            }
            (Self::Memory { memory, queued: _ }, Command::Renew { at, leases }) => Ok(Box::pin(future::ready(Ok(Answered::Renewed { at, statuses: memory.renew(leases, now) })))),
            (Self::Memory { memory, queued: _ }, Command::Settle { ends }) => Ok(Box::pin(future::ready(Ok(Answered::Settled(memory.settle(ends, now)))))),
            (Self::Memory { memory, queued: _ }, Command::Fire { schedule, slot }) => {
                memory.fire(&schedule, slot, now, Timestamp::now());
                Ok(Box::pin(future::ready(Ok(Answered::Fired { slot }))))
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Command::Lease { count }) => {
                let leasing = postgres.lease(count);
                Ok(Box::pin(async move {
                    let envelopes = leasing.await?;
                    let again = envelopes.is_empty().then(|| Instant::now() + REST);
                    Ok(Answered::Leased { envelopes, again })
                }))
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Command::Renew { at, leases }) => {
                let renewing = postgres.renew(leases);
                Ok(Box::pin(async move { Ok(Answered::Renewed { at, statuses: renewing.await? }) }))
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Command::Settle { ends }) => {
                let settling = postgres.settle(ends);
                Ok(Box::pin(async move { Ok(Answered::Settled(settling.await?)) }))
            }
            #[cfg(feature = "postgres")]
            (Self::Postgres(postgres), Command::Fire { schedule, slot }) => {
                let firing = postgres.fire(&schedule, slot);
                Ok(Box::pin(async move {
                    firing.await?;
                    Ok(Answered::Fired { slot })
                }))
            }
            (_, other) => Err(other),
        }
    }

    async fn received(&mut self) -> Option<Event<Channels>> {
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
        let (reading, schedule, store) = match source {
            Source::Queue(queue) => (Reading::Queue, None, queue),
            Source::Schedule { cron, into } => (Reading::Queue, Some(cron), into),
            #[cfg(feature = "postgres")]
            Source::Stream(Stream::Postgres { url, name, app, worker, from }) => {
                let store = Store::Postgres(Postgres::stream(&url, name, format!("{app}/{worker}"), from, retry.attempts, version)?);
                return Ok(Opened::Postgres(Self::spawned(&handle, store, Machine::new(Reading::Stream, retry, timeout, None, Instant::now(), Timestamp::now()))));
            }
            #[cfg(not(feature = "postgres"))]
            Source::Stream(Stream::Postgres { url: _, name: _, app: _, worker: _, from: _ }) => return Err(WorkerError::Unbuilt),
        };
        let machine = Machine::new(reading, retry, timeout, schedule, Instant::now(), Timestamp::now());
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

    fn spawned(handle: &Handle, store: Store, machine: Machine<Channels>) -> Self {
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
    #[cfg(feature = "postgres")]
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

async fn driven(mut store: Store, mut machine: Machine<Channels>, mut asks: UnboundedReceiver<Ask>, mut stops: watch::Receiver<Option<Stop>>) {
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
                    Command::Journal { call, reply } => journaled(&mut store, &mut journals, call, reply, now),
                    Command::Wait { until } => wake = until,
                    Command::End => return,
                    call => flight = store.run(call, now).ok().or(flight),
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
            Some(joined) = journals.join_next() => pending.extend(joined.ok().flatten()),
            received = store.received() => pending.extend(received),
            () = sleeping => pending.push_back(Event::Tick { now: Instant::now(), wall: Timestamp::now() }),
        }
    }
}

fn journaled(store: &mut Store, journals: &mut JoinSet<Option<Event<Channels>>>, call: Call, reply: Reply<messages::Reply>, now: Instant) {
    let named = match &call {
        Call::Step { id, delivery, name: _, result: _ } | Call::Sleep { id, delivery, duration: _ } | Call::Wait { id, delivery, name: _, timeout: _ } => Some((id.clone(), delivery.clone())),
        Call::Emit { queue: _, name: _, payload: _ } | Call::Key { id: _, name: _ } => None,
    };
    match store {
        Store::Memory { memory, queued: _ } => {
            let (result, suspended) = memory.journal(call, now);
            drop(reply.send(result));
            journals.spawn(future::ready(named.map(|(id, delivery)| Event::Journaled { id, delivery, suspended })));
        }
        #[cfg(feature = "postgres")]
        Store::Postgres(postgres) => {
            let journaling = postgres.journal(call);
            journals.spawn(async move {
                let result = journaling.await;
                let suspended = matches!(result, Ok(messages::Reply::Sleep(false) | messages::Reply::Wait(None)));
                drop(reply.send(result));
                named.map(|(id, delivery)| Event::Journaled { id, delivery, suspended })
            });
        }
    }
}
