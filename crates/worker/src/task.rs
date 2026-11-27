use core::time::Duration;
use core::{future, mem};
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, LazyLock};

use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot::error::{RecvError, TryRecvError};
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{self, Instant};

use crate::error::WorkerError;
use crate::memory::Memory;
use crate::messages::{Message, Open, Outcome, Poll, Shutdown, StoreKind};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;

// --- [TYPES] ---------------------------------------------------------------------------

type Reply<T> = oneshot::Sender<Result<T, WorkerError>>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
enum Ask {
    Poll { lease: bool, reply: Reply<Poll> },
    Unread { answer: Result<Poll, WorkerError> },
    Complete(Completion),
    Send { message: Message, reply: Reply<String> },
}

#[derive(Debug)]
struct Completion {
    id: String,
    delivery: String,
    outcome: Outcome,
    reply: Reply<()>,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
enum Store {
    Memory(Memory),
    #[cfg(feature = "postgres")]
    Postgres(Postgres),
}

#[derive(Debug)]
pub struct Worker {
    asks: UnboundedSender<Ask>,
    stops: watch::Sender<Option<Shutdown>>,
    task: Mutex<JoinHandle<()>>,
    joined: OnceCell<Result<(), Arc<JoinError>>>,
}

impl Drop for Worker {
    fn drop(&mut self) { self.task.get_mut().abort(); }
}

impl Worker {
    // --- [OPEN]

    pub fn open(open: &Open) -> Result<Self, WorkerError> {
        #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "One runtime serves a process that has none"))]
        static RUNTIME: LazyLock<Result<Runtime, Arc<io::Error>>> = LazyLock::new(|| Builder::new_multi_thread().enable_all().build().map_err(Arc::new));
        let handle = match Handle::try_current() {
            Ok(current) => current,
            Err(_outside) => RUNTIME.as_ref().map_err(|source| WorkerError::Runtime { source: Arc::clone(source) })?.handle().clone(),
        };
        let _entered = handle.enter();
        let store = match open.source.store() {
            StoreKind::Memory => Store::Memory(Memory::new(open)?),
            #[cfg(feature = "postgres")]
            StoreKind::Postgres => Store::Postgres(Postgres::new(open)?),
            #[cfg(not(feature = "postgres"))]
            StoreKind::Postgres => return Err(WorkerError::Unbuilt),
        };
        let ((asks, asked), (stops, stopped)) = (mpsc::unbounded_channel(), watch::channel(None));
        let task = Mutex::new(handle.spawn(tended(store, asked, stopped)));
        Ok(Self { asks, stops, task, joined: OnceCell::new() })
    }

    // --- [ASKS]

    pub async fn poll(&self, lease: bool) -> Result<Poll, WorkerError> {
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::Poll { lease, reply });
        let mut reading = Reading { worker: self, answer };
        match (&mut reading.answer).await {
            Ok(answered) => answered,
            Err(RecvError { .. }) => self.closed(Ok(Poll::Shutdown)).await,
        }
    }

    pub async fn complete(&self, id: String, delivery: String, outcome: Outcome) -> Result<(), WorkerError> {
        self.asked(|reply| Ask::Complete(Completion { id, delivery, outcome, reply }), Ok(())).await
    }

    pub async fn send(&self, message: Message) -> Result<String, WorkerError> { self.asked(|reply| Ask::Send { message, reply }, Err(WorkerError::Ended)).await }

    pub fn shutdown(&self, asked: Shutdown) { self.stops.send_if_modified(|stop| stop.replace(stop.unwrap_or(asked)).is_none()); }

    async fn asked<T, F>(&self, asking: F, ended: Result<T, WorkerError>) -> Result<T, WorkerError>
    where F: FnOnce(Reply<T>) -> Ask {
        let (reply, answer) = oneshot::channel();
        self.ask(asking(reply));
        match answer.await {
            Ok(answered) => answered,
            Err(RecvError { .. }) => self.closed(ended).await,
        }
    }

    fn ask(&self, ask: Ask) {
        match self.asks.send(ask) {
            Ok(()) => {}
            Err(SendError(unasked)) => drop(unasked),
        }
    }

    async fn closed<T>(&self, ended: Result<T, WorkerError>) -> Result<T, WorkerError> {
        let joined = self.joined.get_or_init(async || (&mut *self.task.lock().await).await.map_err(Arc::new)).await;
        match joined {
            Ok(()) => ended,
            Err(source) => Err(WorkerError::Task { source: Arc::clone(source) }),
        }
    }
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

async fn tended(mut store: Store, mut asks: UnboundedReceiver<Ask>, mut stops: watch::Receiver<Option<Shutdown>>) {
    const REST: Duration = Duration::from_secs(1);
    const fn leased(answer: &Poll) -> bool {
        match answer {
            Poll::Work(_) => true,
            Poll::Cancel { id: _, reason: _ } | Poll::Shutdown => false,
        }
    }
    #[cfg(feature = "postgres")]
    async fn bounded<T, F>(deadline: Option<Duration>, call: F, stops: &mut watch::Receiver<Option<Shutdown>>) -> Option<Result<T, WorkerError>>
    where F: Future<Output = Result<T, WorkerError>> {
        let stalled = async {
            let Some(length) = deadline else { return future::pending().await };
            time::sleep(length).await;
            length
        };
        let answered = tokio::select! {
            answered = call => answered,
            waited = stalled => Err(WorkerError::Stalled { deadline: waited }),
            Ok(()) = stops.changed() => return None,
        };
        match answered {
            Err(WorkerError::Store(_) | WorkerError::Stalled { deadline: _ } | WorkerError::Gathered { sends: _, source: _ }) => None,
            Ok(_)
            | Err(
                WorkerError::Fields { expression: _, count: _ }
                | WorkerError::Element { expression: _ }
                | WorkerError::Cron { expression: _, source: _ }
                | WorkerError::Opened { store: _ }
                | WorkerError::Runtime { source: _ }
                | WorkerError::Unentered(_)
                | WorkerError::Version { installed: _ }
                | WorkerError::Refused(_)
                | WorkerError::Answer(_)
                | WorkerError::Attempt { attempt: _, source: _ }
                | WorkerError::Length { length: _, source: _ }
                | WorkerError::Unanswered(_)
                | WorkerError::Shared
                | WorkerError::Task { source: _ }
                | WorkerError::Ended,
            ) => Some(answered),
        }
    }
    fn handed(polls: &mut VecDeque<(bool, Reply<Poll>)>, held: &mut VecDeque<Poll>, failed: &mut Option<WorkerError>, stopping: bool) -> bool {
        held.retain(|answer| !stopping || !leased(answer));
        if let Some(failure) = failed.take() {
            *failed = match polls.pop_front() {
                Some((_, reply)) => reply.send(Err(failure)).err().and_then(Result::err),
                None => Some(failure),
            };
        }
        for answer in mem::take(held) {
            let (work, ends) = match &answer {
                Poll::Work(_) => (true, false),
                Poll::Cancel { id: _, reason: _ } => (false, false),
                Poll::Shutdown => (false, true),
            };
            let Some((_, reply)) = polls.iter().position(|(leasing, _)| *leasing || !work).and_then(|at| polls.remove(at)) else {
                held.push_back(answer);
                continue;
            };
            match reply.send(Ok(answer)) {
                Ok(()) if ends => return true,
                Ok(()) => {}
                Err(Ok(kept)) => held.push_back(kept),
                Err(Err(failure)) => *failed = Some(failure),
            }
        }
        false
    }
    let (wall, from) = (Timestamp::now(), Instant::now());
    let at = move |instant: Instant| wall + instant.saturating_duration_since(from);
    let (mut polls, mut held, mut completing) = (VecDeque::<(bool, Reply<Poll>)>::new(), VecDeque::new(), VecDeque::<Completion>::new());
    let (mut failed, mut idle, mut rest) = (None, None::<Instant>, None::<Instant>);
    let (mut stopping, mut forced) = (false, true);
    loop {
        let ticked = Instant::now();
        let mut again = false;
        (idle, rest) = (idle.filter(|until| *until > ticked), rest.filter(|until| *until > ticked));
        polls.retain(|(_, reply)| !reply.is_closed());
        let asked = (*stops.borrow_and_update()).filter(|_| !stopping);
        if let Some(asked) = asked {
            match &mut store {
                Store::Memory(memory) => memory.shutdown(asked, at(ticked)),
                #[cfg(feature = "postgres")]
                Store::Postgres(postgres) => postgres.shutdown(asked, at(ticked)),
            }
            (stopping, forced) = (true, true);
        }
        while rest.is_none()
            && let Some(Completion { id, delivery, outcome, reply }) = completing.pop_front()
        {
            let applied = match &mut store {
                Store::Memory(memory) => {
                    memory.complete(&id, &delivery, outcome, at(Instant::now()));
                    Some(Ok(()))
                }
                #[cfg(feature = "postgres")]
                Store::Postgres(postgres) => bounded(postgres.due(at(Instant::now())), postgres.complete(&id, &delivery, outcome), &mut stops).await,
            };
            if let Some(answer) = applied {
                drop(reply.send(answer));
            } else {
                rest = Instant::now().checked_add(REST);
                completing.push_front(Completion { id, delivery, outcome, reply });
            }
        }
        if forced || rest.is_none() {
            let now = at(Instant::now());
            let lease = rest.is_none() && idle.is_none() && polls.iter().any(|(leasing, _)| *leasing) && !held.iter().any(leased);
            let (read, rests) = match &mut store {
                Store::Memory(memory) => (Some(Ok(memory.poll(now, lease))), false),
                #[cfg(feature = "postgres")]
                Store::Postgres(postgres) => (bounded(postgres.due(now), postgres.poll(now, lease), &mut stops).await, true),
            };
            let after = Instant::now();
            forced = false;
            match read {
                Some(Ok(answer)) => {
                    idle = after.checked_add(REST).filter(|_| lease && rests && answer.is_none()).or(idle);
                    (again, failed, rest) = (answer.is_some(), None, None);
                    held.extend(answer);
                }
                Some(Err(refusal)) => (failed, rest) = (Some(refusal), after.checked_add(REST)),
                None => rest = after.checked_add(REST),
            }
        }
        if handed(&mut polls, &mut held, &mut failed, stopping) {
            return;
        }
        if again {
            continue;
        }
        let now = Instant::now();
        let due = match &store {
            Store::Memory(memory) => memory.due(at(now)),
            #[cfg(feature = "postgres")]
            Store::Postgres(postgres) => postgres.due(at(now)),
        };
        let wake = [due.and_then(|left| now.checked_add(left)), idle, rest].into_iter().flatten().min();
        let waited = async {
            match wake {
                Some(until) => time::sleep_until(until).await,
                None => future::pending().await,
            }
        };
        let ask = tokio::select! {
            ask = asks.recv() => ask,
            Ok(()) = stops.changed(), if !stopping => continue,
            () = waited => {
                forced = true;
                continue;
            }
        };
        let Some(ask) = ask else { return };
        match ask {
            Ask::Poll { lease, reply } => polls.push_back((lease, reply)),
            Ask::Unread { answer: Ok(answer) } => held.push_front(answer),
            Ask::Unread { answer: Err(refusal) } => failed = failed.or(Some(refusal)),
            Ask::Complete(completion) => completing.push_back(completion),
            Ask::Send { message, reply } => {
                let sent = match &mut store {
                    Store::Memory(memory) => Ok(memory.send(message, at(Instant::now()))),
                    #[cfg(feature = "postgres")]
                    Store::Postgres(_) => Err(WorkerError::Shared),
                };
                drop(reply.send(sent));
            }
        }
    }
}
