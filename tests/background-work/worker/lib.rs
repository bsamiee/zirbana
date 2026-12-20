use core::num::NonZero;
use core::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use zirbana_worker::error::Fault;
use zirbana_worker::protocol::{Answer, DeadLetter, Envelope, Outcome, Poll, Replay, Reply};
use zirbana_worker::worker::{Config, MemoryQueue, Worker};

mod contract;

pub use contract::Case;

// --- [STORES] --------------------------------------------------------------------------

pub trait Store {
    fn worker(&self, config: Config) -> Worker;

    fn send(&self, send: zirbana_worker::protocol::Send) -> impl Future<Output = Result<String, Fault>> + Send;

    fn emit(&self, name: &str, payload: &RawValue) -> impl Future<Output = Result<usize, Fault>> + Send;

    fn dead(&self, limit: NonZero<u16>) -> impl Future<Output = Result<Vec<DeadLetter>, Fault>> + Send;

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, Fault>> + Send;
}

impl Store for MemoryQueue {
    fn worker(&self, config: Config) -> Worker { self.worker(config) }

    fn send(&self, message: zirbana_worker::protocol::Send) -> impl Future<Output = Result<String, Fault>> + Send { core::future::ready(Ok(self.send(message))) }

    fn emit(&self, name: &str, payload: &RawValue) -> impl Future<Output = Result<usize, Fault>> + Send { core::future::ready(self.emit(name.to_owned(), &payload)) }

    fn dead(&self, limit: NonZero<u16>) -> impl Future<Output = Result<Vec<DeadLetter>, Fault>> + Send { core::future::ready(Ok(self.dead(limit))) }

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, Fault>> + Send { core::future::ready(Ok(self.replay(id))) }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] Fault),
    #[error("{operation} did not answer within {bound:?}")]
    Deadline { operation: &'static str, bound: Duration, source: Elapsed },
    #[error("expected work, received {0:?}")]
    Unworked(Box<Answer>),
    #[error("expected a step result, received {0:?}")]
    UnexpectedReply(Box<Reply>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub const ONE: Poll = Poll { slots: 1 };

pub fn decoded<'text, T: Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_str(text);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source))?;
    Ok(value)
}

pub async fn work(worker: &Worker) -> Result<Envelope, Failed> {
    match answer(worker, ONE, "poll for work").await? {
        Answer::Work(envelope) => Ok(envelope),
        other @ (Answer::Cancel(_) | Answer::Shutdown) => Err(Failed::Unworked(Box::new(other))),
    }
}

pub async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), Fault> { worker.complete(envelope.lease.completion(outcome)).await }

async fn answer(worker: &Worker, poll: Poll, operation: &'static str) -> Result<Answer, Failed> {
    let bound = Duration::from_secs(15);
    Ok(timeout(bound, worker.poll(poll)).await.map_err(|source| Failed::Deadline { operation, bound, source })??)
}
