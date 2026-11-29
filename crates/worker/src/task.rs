use core::num::NonZero;
use core::pin::Pin;
use core::time::Duration;
use core::{future, iter, mem};
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, LazyLock};

use croner::Direction;
use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot::error::{RecvError, TryRecvError};
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{self, Instant};

use crate::decisions::{Cron, Lease, Leases, Next, Step, next, slot};
use crate::error::WorkerError;
use crate::memory::Memory;
use crate::messages::{Completion, Envelope, Message, Open, Poll, Polling, Queue, Reason, Retry, Shutdown, Source};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [TYPES] ---------------------------------------------------------------------------

type Reply<T> = oneshot::Sender<Result<T, WorkerError>>;

type Call<T> = Pin<Box<dyn Future<Output = T> + Send>>;

// --- [CONSTANTS] -----------------------------------------------------------------------

const REST: Duration = Duration::from_secs(1);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Ask {
    Poll { lease: bool, reply: Reply<Poll> },
    Unread { answer: Result<Poll, WorkerError> },
    Complete { completion: Completion, reply: Reply<()> },
}

#[derive(Debug)]
enum Queued {
    Send { message: Message, reply: oneshot::Sender<String> },
    Dead { reply: oneshot::Sender<Vec<Envelope>> },
}

#[derive(Debug)]
struct End {
    id: String,
    delivery: String,
    attempt: NonZero<u32>,
    next: Next,
    reply: Option<Reply<()>>,
}

#[derive(Debug)]
enum Called {
    Leased { at: Timestamp, leased: Result<Vec<Envelope>, WorkerError> },
    Renewed { at: Timestamp, owed: Vec<(String, String, u64)>, answers: Vec<Result<bool, WorkerError>> },
    Ended { end: End, held: Result<bool, WorkerError> },
    Fired { due: Timestamp, sent: Result<Option<String>, WorkerError> },
}

#[derive(Debug, Clone, Copy, Default)]
enum Reader {
    #[default]
    Ready,
    Resting(Instant),
    Idle(Instant),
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
    // --- [CALLS]

    fn lease(&mut self, wanted: NonZero<usize>, now: Timestamp) -> Call<Result<Vec<Envelope>, WorkerError>> {
        match self {
            Self::Memory { memory, queued: _ } => {
                let leased = iter::from_fn(|| memory.lease(now)).take(wanted.get()).collect::<Vec<_>>();
                Box::pin(future::ready(Ok(leased)))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Box::pin(postgres.lease(wanted)),
        }
    }

    fn renew(&self, leases: Vec<(String, String)>) -> Call<Vec<Result<bool, WorkerError>>> {
        match self {
            Self::Memory { memory: _, queued: _ } => {
                let renewed = leases.into_iter().map(|_| Ok(true)).collect::<Vec<_>>();
                Box::pin(future::ready(renewed))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Box::pin(postgres.renew(leases)),
        }
    }

    fn end(&mut self, end: &End, now: Timestamp) -> Call<Result<bool, WorkerError>> {
        match self {
            Self::Memory { memory, queued: _ } => {
                memory.ended(&end.id, end.delivery.clone(), end.attempt, end.next, now);
                Box::pin(future::ready(Ok::<_, WorkerError>(true)))
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Box::pin(postgres.end(end.id.clone(), end.delivery.clone(), end.next)),
        }
    }

    fn fire(&mut self, due: Timestamp, now: Timestamp) -> Call<Result<Option<String>, WorkerError>> {
        match self {
            Self::Memory { memory, queued: _ } => Box::pin(future::ready(Ok::<_, WorkerError>(Some(memory.fire(due, now))))),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Box::pin(postgres.schedule(due)),
        }
    }

    fn returned(&mut self, lapsed: impl Iterator<Item = (String, Lease)>, now: Timestamp) {
        match self {
            Self::Memory { memory, queued: _ } =>
                for (id, lease) in lapsed {
                    memory.ended(&id, lease.delivery, lease.attempt, Next::Delayed(Duration::ZERO), now);
                },
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => lapsed.for_each(drop),
        }
    }

    async fn received(&mut self, at: impl Fn(Instant) -> Timestamp) {
        match self {
            Self::Memory { memory, queued } => match queued.recv().await {
                Some(Queued::Send { message, reply }) => match reply.send(memory.send(message, at(Instant::now()))) {
                    Ok(()) => {}
                    Err(unread) => drop(unread),
                },
                Some(Queued::Dead { reply }) => drop(reply.send(memory.dead(at(Instant::now())).cloned().collect())),
                None => future::pending().await,
            },
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => future::pending().await,
        }
    }

    // --- [READ]

    fn ready(&self, now: Timestamp) -> Option<Duration> {
        match self {
            Self::Memory { memory, queued: _ } => memory.ready(now),
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => Some(Duration::ZERO),
        }
    }

    const fn idle(&self) -> Option<Duration> {
        match self {
            Self::Memory { memory: _, queued: _ } => None,
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => Some(REST),
        }
    }
}

#[derive(Default)]
struct Tending {
    leases: Leases,
    retry: Retry,
    schedule: Option<(Cron, Option<Timestamp>)>,
    polls: VecDeque<(bool, Reply<Poll>)>,
    held: VecDeque<Result<Poll, WorkerError>>,
    work: VecDeque<Envelope>,
    ends: VecDeque<End>,
    reader: Reader,
    call: Option<Call<Called>>,
}

impl Tending {
    // --- [ASKS]

    fn asked(&mut self, ask: Ask) {
        match ask {
            Ask::Poll { lease, reply } => self.polls.push_back((lease, reply)),
            Ask::Unread { answer: Ok(Poll::Work(envelope)) } => self.kept(envelope),
            Ask::Unread { answer: answer @ (Ok(Poll::Cancel { id: _, reason: _ } | Poll::Shutdown) | Err(_)) } => self.held.push_front(answer),
            Ask::Complete { completion: Completion { id, delivery, outcome }, reply } => match self.leases.answered(&id, &delivery) {
                Some(attempt) => self.ends.push_back(End { id, delivery, attempt, next: next(&self.retry, attempt, outcome), reply: Some(reply) }),
                None => drop(reply.send(Ok(()))),
            },
        }
    }

    fn stopped(&mut self, asked: Shutdown, now: Timestamp) {
        self.leases.shutdown(asked, now);
        for envelope in mem::take(&mut self.work) {
            self.released(envelope);
        }
    }

    fn kept(&mut self, envelope: Envelope) {
        if self.leases.stopping() {
            self.released(envelope);
            return;
        }
        self.work.push_back(envelope);
    }

    fn released(&mut self, envelope: Envelope) {
        let Envelope { id, delivery, attempt, enqueued: _, headers: _, payload: _ } = envelope;
        if self.leases.answered(&id, &delivery).is_some() {
            self.ends.push_back(End { id, delivery, attempt, next: Next::Delayed(Duration::ZERO), reply: None });
        }
    }

    // --- [DECISIONS]

    fn decided(&mut self, store: &mut Store, now: Timestamp) {
        let cancels = self.leases.timed_out(now).into_iter().map(|id| Ok(Poll::Cancel { id, reason: Reason::Timeout }));
        self.held.extend(cancels);
        store.returned(self.leases.lapsed(now), now);
        match self.call.is_none().then(|| self.leases.stop(now)).flatten() {
            Some(Step::Release(running)) => running.into_iter().for_each(|(id, delivery, attempt)| {
                self.held.push_back(Ok(Poll::Cancel { id: id.clone(), reason: Reason::Shutdown }));
                self.ends.push_back(End { id, delivery, attempt, next: Next::Delayed(Duration::ZERO), reply: None });
            }),
            Some(Step::End) => self.held.push_back(Ok(Poll::Shutdown)),
            None => {}
        }
    }

    fn handed(&mut self) -> bool {
        self.polls.retain(|(_, reply)| !reply.is_closed());
        while let Some(answer) = self.held.pop_front() {
            let Some((_, reply)) = self.polls.pop_front() else {
                self.held.push_front(answer);
                break;
            };
            let last = matches!(answer, Ok(Poll::Shutdown));
            match reply.send(answer) {
                Ok(()) if last => return true,
                Ok(()) => {}
                Err(unsent) => self.held.push_front(unsent),
            }
        }
        while let Some(envelope) = self.work.pop_front() {
            let Some((_, reply)) = self.polls.iter().position(|(lease, _)| *lease).and_then(|at| self.polls.remove(at)) else {
                self.work.push_front(envelope);
                break;
            };
            if let Err(Ok(Poll::Work(unsent))) = reply.send(Ok(Poll::Work(envelope))) {
                self.work.push_front(unsent);
            }
        }
        false
    }

    // --- [CALLS]

    fn called(&mut self, store: &mut Store, now: Timestamp, instant: Instant) -> Option<Call<Called>> {
        if let Reader::Resting(until) | Reader::Idle(until) = self.reader
            && until <= instant
        {
            self.reader = Reader::Ready;
        }
        if matches!(self.reader, Reader::Resting(_)) {
            return None;
        }
        self.ending(store, now).or_else(|| self.renewal(store, now)).or_else(|| self.firing(store, now)).or_else(|| self.leasing(store, now))
    }

    fn ending(&mut self, store: &mut Store, now: Timestamp) -> Option<Call<Called>> {
        let gone = self.ends.iter().take_while(|end| !self.leases.holds(&end.id, &end.delivery)).count();
        self.ends.drain(..gone).filter_map(|end| end.reply).for_each(|reply| drop(reply.send(Ok(()))));
        let end = self.ends.pop_front()?;
        let call = store.end(&end, now);
        Some(Box::pin(async move { Called::Ended { held: call.await, end } }))
    }

    fn renewal(&self, store: &Store, now: Timestamp) -> Option<Call<Called>> {
        let owed = self.leases.renewing(now);
        let call = (!owed.is_empty()).then(|| store.renew(owed.iter().map(|(id, delivery, _)| (id.clone(), delivery.clone())).collect()))?;
        Some(Box::pin(async move { Called::Renewed { at: now, answers: call.await, owed } }))
    }

    fn firing(&self, store: &mut Store, now: Timestamp) -> Option<Call<Called>> {
        let (cron, fired) = self.schedule.as_ref().filter(|_| !self.leases.stopping())?;
        let due = slot(cron, now, Direction::Backward).filter(|newest| Some(*newest) != *fired)?;
        let call = store.fire(due, now);
        Some(Box::pin(async move { Called::Fired { due, sent: call.await } }))
    }

    fn leasing(&self, store: &mut Store, now: Timestamp) -> Option<Call<Called>> {
        let readable = matches!(self.reader, Reader::Ready) && !self.leases.stopping() && store.ready(now).is_some_and(|wait| wait.is_zero());
        let wanted = NonZero::new(self.polls.iter().filter(|(lease, _)| *lease).count()).filter(|_| readable)?;
        let call = store.lease(wanted, now);
        Some(Box::pin(async move { Called::Leased { at: now, leased: call.await } }))
    }

    fn applied(&mut self, called: Called, store: &Store, after: Instant) {
        match called {
            Called::Leased { at, leased: Ok(envelopes) } => {
                let idle = store.idle().filter(|_| envelopes.is_empty()).and_then(|wait| after.checked_add(wait));
                self.reader = idle.map_or(Reader::Ready, Reader::Idle);
                for envelope in envelopes {
                    self.leases.hand(envelope.id.clone(), envelope.delivery.clone(), envelope.attempt, at);
                    self.kept(envelope);
                }
            }
            Called::Renewed { at, owed, answers } => iter::zip(owed, answers).for_each(|((id, delivery, made), answer)| match answer {
                Ok(true) => self.leases.renewed(&id, made, at),
                Ok(false) => self.leases.take(&id, &delivery),
                Err(failure) => self.failed(failure, after),
            }),
            Called::Ended { end, held: Ok(_) } => {
                self.leases.take(&end.id, &end.delivery);
                if let Some(reply) = end.reply {
                    drop(reply.send(Ok(())));
                }
            }
            Called::Ended { end, held: Err(failure) } => match (self.rested(failure, after), end.reply) {
                (None, reply) => self.ends.push_front(End { reply, ..end }),
                (Some(refusal), Some(reply)) => drop(reply.send(Err(refusal))),
                (Some(_), None) => {}
            },
            Called::Fired { due, sent: Ok(_) } =>
                if let Some((_, fired)) = &mut self.schedule {
                    *fired = Some(due);
                },
            Called::Leased { at: _, leased: Err(failure) } | Called::Fired { due: _, sent: Err(failure) } => self.failed(failure, after),
        }
    }

    fn failed(&mut self, failure: WorkerError, after: Instant) {
        let refused = self.rested(failure, after);
        self.held.extend(refused.map(Err));
    }

    #[cfg_attr(not(feature = "postgres"), expect(clippy::unnecessary_wraps, reason = "The PostgreSQL store alone fails a call transiently, so its build alone answers `None`"))]
    fn rested(&mut self, failure: WorkerError, after: Instant) -> Option<WorkerError> {
        self.reader = after.checked_add(REST).map_or(Reader::Ready, Reader::Resting);
        #[cfg(feature = "postgres")]
        if matches!(failure, WorkerError::Store(_)) {
            return None;
        }
        Some(failure)
    }

    // --- [WAKE]

    fn wake(&self, store: &Store, now: Timestamp, instant: Instant) -> Option<Instant> {
        let after = |wait: Duration| instant.checked_add(wait);
        let paused = match self.reader {
            Reader::Ready => None,
            Reader::Resting(until) | Reader::Idle(until) => Some(until),
        };
        let visible = store.ready(now).filter(|wait| !wait.is_zero()).and_then(after);
        let coming = self.schedule.as_ref().and_then(|(cron, _)| slot(cron, now, Direction::Forward));
        let fires = coming.and_then(|slot| after(slot.duration_since(now).unsigned_abs()));
        [paused, visible, self.leases.due(now).and_then(after), fires].into_iter().flatten().min()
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
            Err(source) => Err(WorkerError::Task { source: Arc::clone(source) }),
        }
    }
}

#[derive(Debug)]
pub struct Worker {
    asks: UnboundedSender<Ask>,
    stops: watch::Sender<Option<Shutdown>>,
    task: Spawned,
}

impl Worker {
    // --- [OPEN]

    pub fn open(open: Open) -> Result<Opened, WorkerError> {
        let handle = runtime()?;
        let _entered = handle.enter();
        let Open { source, timeout, retry } = open;
        let (queue, schedule) = match source {
            Source::Queue(queue) => (queue, None),
            Source::Schedule { cron, into } => (into, Some((cron, None))),
        };
        let tending = Tending { leases: Leases::new(timeout), retry, schedule, ..Tending::default() };
        let spawned = |store: Store| {
            let ((asks, asked), (stops, stopped)) = (mpsc::unbounded_channel(), watch::channel(None));
            Self { asks, stops, task: Spawned::new(handle.spawn(tended(store, tending, asked, stopped))) }
        };
        match queue {
            Queue::Memory => {
                let (queued, received) = mpsc::unbounded_channel();
                Ok(Opened::Memory(spawned(Store::Memory { memory: Memory::new(retry.attempts), queued: received }), MemoryQueue { queued }))
            }
            #[cfg(feature = "postgres")]
            Queue::Postgres { url, name } => Ok(Opened::Postgres(spawned(Store::Postgres(Postgres::new(&url, name, retry.attempts)?)))),
            #[cfg(not(feature = "postgres"))]
            Queue::Postgres { url: _, name: _ } => Err(WorkerError::Unbuilt),
        }
    }

    // --- [ASKS]

    pub async fn poll(&self, polling: Polling) -> Result<Poll, WorkerError> {
        let Polling { lease } = polling;
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::Poll { lease, reply });
        let mut reading = Reading { worker: self, answer };
        match (&mut reading.answer).await {
            Ok(answered) => answered,
            Err(RecvError { .. }) => self.task.ended(Ok(Poll::Shutdown)).await,
        }
    }

    pub async fn complete(&self, completion: Completion) -> Result<(), WorkerError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::Complete { completion, reply });
        match answer.await {
            Ok(answered) => answered,
            Err(RecvError { .. }) => self.task.ended(Ok(())).await,
        }
    }

    pub fn shutdown(&self, asked: Shutdown) { self.stops.send_if_modified(|stop| stop.replace(stop.unwrap_or(asked)).is_none()); }

    fn ask(&self, ask: Ask) {
        match self.asks.send(ask) {
            Ok(()) => {}
            Err(SendError(unasked)) => drop(unasked),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryQueue {
    queued: UnboundedSender<Queued>,
}

impl MemoryQueue {
    pub async fn send(&self, message: Message) -> Result<String, WorkerError> { self.asked(|reply| Queued::Send { message, reply }).await }

    pub async fn dead(&self) -> Result<Vec<Envelope>, WorkerError> { self.asked(|reply| Queued::Dead { reply }).await }

    async fn asked<T>(&self, asking: impl FnOnce(oneshot::Sender<T>) -> Queued) -> Result<T, WorkerError> {
        let (reply, answer) = oneshot::channel();
        match self.queued.send(asking(reply)) {
            Ok(()) => {}
            Err(SendError(unasked)) => drop(unasked),
        }
        answer.await.map_err(|RecvError { .. }| WorkerError::Ended)
    }
}

#[derive(Debug)]
pub enum Opened {
    Memory(Worker, MemoryQueue),
    #[cfg(feature = "postgres")]
    Postgres(Worker),
}

struct Reading<'worker> {
    worker: &'worker Worker,
    answer: oneshot::Receiver<Result<Poll, WorkerError>>,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        match self.answer.try_recv() {
            Ok(answer) => self.worker.ask(Ask::Unread { answer }),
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

async fn tended(mut store: Store, mut tending: Tending, mut asks: UnboundedReceiver<Ask>, mut stops: watch::Receiver<Option<Shutdown>>) {
    let (wall, from) = (Timestamp::now(), Instant::now());
    let at = move |instant: Instant| wall + instant.saturating_duration_since(from);
    loop {
        let instant = Instant::now();
        let now = at(instant);
        let asked = *stops.borrow_and_update();
        if let Some(asked) = asked.filter(|_| !tending.leases.stopping()) {
            tending.stopped(asked, now);
        }
        tending.decided(&mut store, now);
        if tending.handed() {
            return;
        }
        tending.call = tending.call.take().or_else(|| tending.called(&mut store, now, instant));
        let (wake, stopping) = (tending.wake(&store, now, instant), tending.leases.stopping());
        let waited = async move {
            match wake {
                Some(until) => time::sleep_until(until).await,
                None => future::pending().await,
            }
        };
        let call = &mut tending.call;
        let calling = async move {
            match call {
                Some(pending) => pending.await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            biased;
            called = calling => {
                tending.call = None;
                tending.applied(called, &store, Instant::now());
            }
            ask = asks.recv() => match ask {
                Some(ask) => tending.asked(ask),
                None => return,
            },
            Ok(()) = stops.changed(), if !stopping => {}
            () = store.received(at) => {}
            () = waited => {}
        }
    }
}
