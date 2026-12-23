use core::num::NonZero;
use core::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use zirbana_jobs::dead_letters::Replay;
use zirbana_jobs::{DeadLetter, Envelope, HandlerResponse, JobsError, MemoryQueue, Outcome, Poll, ScheduleError, Worker, WorkerConfig, WorkerEvent};

mod contract;

pub use contract::Case;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Store {
    fn worker(&self, config: WorkerConfig) -> Worker;

    fn send(&self, send: zirbana_jobs::NewJob) -> impl Future<Output = Result<String, JobsError>> + Send;

    fn signal(&self, name: &str, payload: &RawValue) -> impl Future<Output = Result<usize, JobsError>> + Send;

    fn dead_letters(&self, limit: NonZero<u16>) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>> + Send;

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, JobsError>> + Send;
}

impl Store for MemoryQueue {
    fn worker(&self, config: WorkerConfig) -> Worker { self.worker(config) }

    fn send(&self, message: zirbana_jobs::NewJob) -> impl Future<Output = Result<String, JobsError>> + Send { core::future::ready(Ok(self.send(message))) }

    fn signal(&self, name: &str, payload: &RawValue) -> impl Future<Output = Result<usize, JobsError>> + Send { core::future::ready(self.signal(name.to_owned(), &payload)) }

    fn dead_letters(&self, limit: NonZero<u16>) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>> + Send { core::future::ready(Ok(self.dead_letters(limit))) }

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, JobsError>> + Send { core::future::ready(Ok(self.replay(id))) }
}

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Worker(#[from] JobsError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error("{operation} did not answer within {bound:?}")]
    Deadline { operation: &'static str, bound: Duration, source: Elapsed },
    #[error("expected work, received {0:?}")]
    Unworked(Box<WorkerEvent>),
    #[error("expected a step result, received {0:?}")]
    UnexpectedReply(Box<HandlerResponse>),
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
        WorkerEvent::Work(envelope) => Ok(envelope),
        other @ (WorkerEvent::Cancel(_) | WorkerEvent::Shutdown) => Err(Failed::Unworked(Box::new(other))),
    }
}

pub async fn completed(worker: &Worker, envelope: &Envelope, outcome: Outcome) -> Result<(), JobsError> { worker.complete(envelope.lease.completion(outcome)).await }

async fn answer(worker: &Worker, poll: Poll, operation: &'static str) -> Result<WorkerEvent, Failed> {
    let bound = Duration::from_secs(15);
    Ok(timeout(bound, worker.poll(poll)).await.map_err(|source| Failed::Deadline { operation, bound, source })??)
}
