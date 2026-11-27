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

type Reply<T> = oneshot::Sender<Result<T, WorkerError>>;

#[derive(Debug)]
enum Ask {
    Poll(bool, Reply<Poll>),
    Complete { id: String, delivery: String, outcome: Outcome, reply: Reply<()> },
    Send(Message, Reply<String>),
    Shutdown(Shutdown),
}

#[derive(Debug)]
pub struct Worker {
    asks: mpsc::UnboundedSender<Ask>,
    task: JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) { self.task.abort(); }
}

impl Worker {
    pub fn open(open: Open) -> Result<Self, WorkerError> {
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

    pub async fn poll(&self, lease: bool) -> Result<Poll, WorkerError> { self.asked(|reply| Ask::Poll(lease, reply)).await.unwrap_or(Ok(Poll::Shutdown)) }

    pub async fn complete(&self, id: String, delivery: String, outcome: Outcome) -> Result<(), WorkerError> {
        self.asked(|reply| Ask::Complete { id, delivery, outcome, reply }).await.unwrap_or(Ok(()))
    }

    pub async fn send(&self, message: Message) -> Result<String, WorkerError> { self.asked(|reply| Ask::Send(message, reply)).await.unwrap_or(Err(WorkerError::Ended)) }

    pub fn shutdown(&self, asked: Shutdown) { self.ask(Ask::Shutdown(asked)); }

    async fn asked<T>(&self, asking: impl FnOnce(Reply<T>) -> Ask) -> Option<Result<T, WorkerError>> {
        let (reply, answer) = oneshot::channel();
        self.ask(asking(reply));
        answer.await.ok()
    }

    fn ask(&self, ask: Ask) {
        if let Err(SendError(ended)) = self.asks.send(ask) {
            drop(ended);
        }
    }
}

#[derive(Debug)]
enum Store {
    Memory(Memory),
    #[cfg(feature = "postgres")]
    Postgres(Postgres),
}

impl Store {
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

    fn due(&self, now: Timestamp) -> Option<Duration> {
        match self {
            Self::Memory(memory) => memory.due(now),
            #[cfg(feature = "postgres")]
            Self::Postgres(postgres) => postgres.due(now),
        }
    }

    const fn rests(&self) -> bool {
        match self {
            Self::Memory(_) => false,
            #[cfg(feature = "postgres")]
            Self::Postgres(_) => true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    at: Timestamp,
    from: Instant,
}

impl Clock {
    fn at(self, ticked: Instant) -> Timestamp { self.at + ticked.saturating_duration_since(self.from) }
}

async fn tended(mut store: Store, mut asks: mpsc::UnboundedReceiver<Ask>, clock: Clock) {
    const REST: Duration = Duration::from_secs(1);
    const fn leased(answer: &Poll) -> bool {
        match answer {
            Poll::Work(_) => true,
            Poll::Cancel { id: _, reason: _ } | Poll::Shutdown => false,
        }
    }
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
                    held.retain(|answer| !leased(answer));
                }
                None => return,
            },
            () = waited => {}
        }
    }
}
