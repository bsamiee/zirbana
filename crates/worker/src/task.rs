//! The task of the core each opened worker runs: it renews each running lease, cancels a handler at its `timeout`, and orders shutdown
//! whether or not a binding polls, answers the poll a binding keeps open with work only where that poll leases, and reads its store again at
//! once after work and a second after none (decisions 97, 305, and 639).
//!
//! A worker's calls reach its task as asks on a channel and wait on a reply of their own, so a call awaited on any executor makes no I/O of
//! its own, and the task reads its clock from tokio's, which a paused test clock drives.

use core::time::Duration;
use core::{future, iter, mem};
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, LazyLock};

use jiff::Timestamp;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};

use crate::decisions::{Message, Open, Outcome, Poll, Shutdown, Source, WorkerError};
use crate::memory::Memory;
#[cfg(feature = "postgres")]
use crate::postgres::{self, Postgres};

/// The reply a worker's call waits on.
type Reply<T> = oneshot::Sender<Result<T, WorkerError>>;

/// What a worker's call asks of its task.
#[derive(Debug)]
enum Ask {
    /// A poll, which may take work where it leases.
    Poll(bool, Reply<Poll>),
    Complete {
        id: String,
        delivery: String,
        outcome: Outcome,
        reply: Reply<()>,
    },
    Send(Message, Reply<String>),
    Shutdown(Shutdown),
}

/// One worker a binding opened, whose task runs until a poll takes its shutdown or the worker drops, which aborts it.
#[derive(Debug)]
pub struct Worker {
    asks: mpsc::UnboundedSender<Ask>,
    task: JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) { self.task.abort(); }
}

impl Worker {
    /// Opens the worker `open` states on the tokio runtime current here, else on the one the core builds for its process, its store a queue
    /// held in memory or the one pool this process holds for its database URL.
    pub fn open(open: Open) -> Result<Self, WorkerError> {
        /// The one multi-thread runtime the core builds for a process that opens a worker outside every runtime, as PyO3 and the C
        /// interface do.
        #[cfg_attr(dylint_lib = "rasm_lints", expect(interior_mutable_static, reason = "Decision 639: one runtime serves a process that has none"))]
        static RUNTIME: LazyLock<Result<Runtime, Arc<io::Error>>> = LazyLock::new(|| Builder::new_multi_thread().enable_all().build().map_err(Arc::new));
        let handle = match Handle::try_current() {
            Ok(current) => current,
            Err(_outside) => RUNTIME.as_ref().map_err(|source| WorkerError::Runtime { source: Arc::clone(source) })?.handle().clone(),
        };
        let _entered = handle.enter();
        let store = Store::opened(open)?;
        let clock = Clock { at: Timestamp::now(), from: Instant::now() };
        let (asks, asked) = mpsc::unbounded_channel();
        Ok(Self { asks, task: handle.spawn(tended(store, asked, clock)) })
    }

    /// What the worker's task answers at once or once it falls due: a failure of its store, a cancel, the shutdown, or where `lease` holds,
    /// as it does while a handler is free, work; the shutdown again once the task ended.
    pub async fn poll(&self, lease: bool) -> Result<Poll, WorkerError> { self.asked(|reply| Ask::Poll(lease, reply)).await.unwrap_or(Ok(Poll::Shutdown)) }

    /// Ends the work of `id` under `delivery` by `outcome`, nothing where that delivery holds no lease of it, as once the task ended.
    pub async fn complete(&self, id: String, delivery: String, outcome: Outcome) -> Result<(), WorkerError> {
        self.asked(|reply| Ask::Complete { id, delivery, outcome, reply }).await.unwrap_or(Ok(()))
    }

    /// Sends `message` into the queue of a worker on the memory store, which no other sender reaches, and returns its id, waking an idle poll.
    pub async fn send(&self, message: Message) -> Result<String, WorkerError> { self.asked(|reply| Ask::Send(message, reply)).await.unwrap_or(Err(WorkerError::Ended)) }

    /// Starts the shutdown `asked` states, whose running work has its grace to finish, unless one started before.
    pub fn shutdown(&self, asked: Shutdown) { self.ask(Ask::Shutdown(asked)); }

    /// The task's answer to the ask `asking` builds around its reply, none once the task ended.
    async fn asked<T>(&self, asking: impl FnOnce(Reply<T>) -> Ask) -> Option<Result<T, WorkerError>> {
        let (reply, answer) = oneshot::channel();
        self.ask(asking(reply));
        answer.await.ok()
    }

    /// Hands `ask` to the task, which drops it with its reply once the task ended.
    fn ask(&self, ask: Ask) {
        // The channel hands back what an ended task cannot take, and its reply drops with it, answering that the task ended
        if let Err(SendError(ended)) = self.asks.send(ask) {
            drop(ended);
        }
    }
}

/// The store a worker's task reads.
#[derive(Debug)]
enum Store {
    Memory(Memory),
    #[cfg(feature = "postgres")]
    Postgres(Postgres),
}

impl Store {
    /// The store `open` names, refused where this build leaves it out.
    fn opened(open: Open) -> Result<Self, WorkerError> {
        match &open.source {
            Source::Memory => Ok(Self::Memory(Memory::new(&open))),
            #[cfg(feature = "postgres")]
            Source::Postgres { url, name: _ } => Ok(Self::Postgres(Postgres::new(postgres::pool(url)?, open)?)),
            #[cfg(not(feature = "postgres"))]
            Source::Postgres { url: _, name: _ } => Err(WorkerError::Unbuilt),
        }
    }

    #[cfg_attr(not(feature = "postgres"), expect(clippy::unused_async, reason = "The memory store answers at once, and the PostgreSQL store awaits"))]
    async fn poll(&mut self, now: Timestamp, lease: bool) -> Result<Option<Poll>, WorkerError> {
        match self {
            Self::Memory(memory) => Ok(memory.poll(now, lease)),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Ok(postgres.poll(now, lease).await?),
        }
    }

    #[cfg_attr(not(feature = "postgres"), expect(clippy::unused_async, reason = "The memory store answers at once, and the PostgreSQL store awaits"))]
    async fn complete(&mut self, id: &str, delivery: &str, outcome: Outcome, now: Timestamp) -> Result<(), WorkerError> {
        match self {
            Self::Memory(memory) => {
                memory.complete(id, delivery, outcome, now);
                Ok(())
            }
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => Ok(postgres.complete(id, delivery, outcome).await?),
        }
    }

    fn send(&mut self, message: Message, now: Timestamp) -> Result<String, WorkerError> {
        match self {
            Self::Memory(memory) => Ok(memory.send(message, now)),
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => Err(WorkerError::Shared),
        }
    }

    fn shutdown(&mut self, asked: Shutdown, now: Timestamp) {
        match self {
            Self::Memory(memory) => memory.shutdown(asked, now),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => postgres.shutdown(asked, now),
        }
    }

    /// How long from `now` until a poll answers otherwise.
    fn due(&self, now: Timestamp) -> Option<Duration> {
        match self {
            Self::Memory(memory) => memory.due(now),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => postgres.due(now),
        }
    }

    /// Whether a read that returned no work rests before the next, as a read the server answers does, where a queue in memory states
    /// when its next work grows visible.
    const fn rests(&self) -> bool {
        match self {
            Self::Memory(_) => false,
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => true,
        }
    }
}

/// The instant a worker opened at on the wall clock and on tokio's, from which its task reads each instant of its store.
#[derive(Debug, Clone, Copy)]
struct Clock {
    at: Timestamp,
    from: Instant,
}

impl Clock {
    /// The instant on the wall clock `ticked` falls on, which a clock past the year 9999 never reaches.
    fn at(self, ticked: Instant) -> Timestamp { self.at + ticked.saturating_duration_since(self.from) }
}

/// Runs a worker over `store` until its asks end or a poll takes its shutdown, answering each open poll in the order it arrived.
async fn tended(mut store: Store, mut asks: mpsc::UnboundedReceiver<Ask>, clock: Clock) {
    /// How long a worker on the PostgreSQL store waits after a read that returned no work, or after its store failed (decision 305).
    const REST: Duration = Duration::from_secs(1);
    /// Whether `answer` hands out work, which only a poll that leases takes.
    const fn leased(answer: &Poll) -> bool {
        match answer {
            Poll::Work(_) => true,
            Poll::Cancel { id: _, reason: _ } | Poll::Shutdown => false,
        }
    }
    // Hands the failure to the first open poll, then each held answer in order to the first open poll that takes it, keeping what no poll
    // took, and answers whether it handed the shutdown, the last answer
    let handed = |failed: &mut Option<WorkerError>, held: &mut VecDeque<Poll>, polls: &mut VecDeque<(bool, Reply<Poll>)>| {
        if let Some(failure) = failed.take() {
            *failed = match polls.pop_front() {
                Some((_, reply)) => reply.send(Err(failure)).err().and_then(Result::err),
                None => Some(failure),
            };
        }
        for answer in mem::take(held) {
            let taker = polls.iter().position(|(lease, _)| *lease || !leased(&answer)).and_then(|index| polls.remove(index));
            let ends = match answer {
                Poll::Shutdown => true,
                Poll::Work(_) | Poll::Cancel { id: _, reason: _ } => false,
            };
            match taker.map(|(_, reply)| reply) {
                Some(reply) => match reply.send(Ok(answer)) {
                    Ok(()) if ends => return true,
                    Ok(()) => {}
                    Err(Ok(kept)) => held.push_back(kept),
                    Err(Err(failure)) => *failed = Some(failure),
                },
                None => held.push_back(answer),
            }
        }
        false
    };
    let mut polls = VecDeque::<(bool, Reply<Poll>)>::new();
    let (mut held, mut failed, mut rest) = (VecDeque::new(), None, None::<Instant>);
    loop {
        let ticked = Instant::now();
        let now = clock.at(ticked);
        rest = rest.filter(|until| *until > ticked);
        loop {
            polls.retain(|(_, reply)| !reply.is_closed());
            // A read leases only for a poll that leases, while no work it took waits for one
            let lease = rest.is_none() && polls.iter().any(|(lease, _)| *lease) && !held.iter().any(leased);
            let read = store.poll(now, lease).await;
            let again = matches!(read, Ok(Some(_)));
            match read {
                Ok(Some(answer)) => held.push_back(answer),
                Ok(None) if lease && store.rests() => rest = ticked.checked_add(REST),
                Ok(None) => {}
                Err(failure) => (failed, rest) = (Some(failure), ticked.checked_add(REST)),
            }
            if handed(&mut failed, &mut held, &mut polls) {
                return;
            }
            if !again {
                break;
            }
        }
        let wake = iter::chain(store.due(now).and_then(|left| ticked.checked_add(left)), rest).min();
        let waited = async {
            match wake {
                Some(at) => time::sleep_until(at).await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            ask = asks.recv() => match ask {
                Some(Ask::Poll(lease, reply)) => polls.push_back((lease, reply)),
                Some(Ask::Complete { id, delivery, outcome, reply }) => drop(reply.send(store.complete(&id, &delivery, outcome, clock.at(Instant::now())).await)),
                Some(Ask::Send(message, reply)) => drop(reply.send(store.send(message, clock.at(Instant::now())))),
                Some(Ask::Shutdown(asked)) => {
                    store.shutdown(asked, clock.at(Instant::now()));
                    // Work no poll took yet stays its store's to cancel and release, and reaches no handler under shutdown
                    held.retain(|answer| !leased(answer));
                }
                None => return,
            },
            () = waited => {}
        }
    }
}
