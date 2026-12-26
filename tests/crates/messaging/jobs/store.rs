use core::{future::ready, num::NonZero, time::Duration};

use jiff::Timestamp;
use serde::Deserialize;
use tokio::time::{self, timeout};
use tokio::{task::yield_now, time::error::Elapsed};
use uuid::Uuid;
use zirbana_jobs::{DeadLetter, Envelope, GroupChange, JobStatus, JobsError, Lease, MemoryQueue, NewJob, Replay, ScheduleError, Worker, WorkerConfig, WorkerEvent};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct Counts {
    pub ready: usize,
    pub delayed: usize,
    pub leased: usize,
    pub suspended: usize,
    pub dead: usize,
    pub finished_through: usize,
    pub lag: usize,
}

pub trait Store {
    const IS_STREAM: bool = false;
    const ANSWERS_SENDERS: bool = true;
    const IS_RENEWED: bool = false;

    fn worker(&self, config: WorkerConfig) -> Worker;

    fn send(&self, job: &NewJob) -> impl Future<Output = Result<Uuid, JobsError>>;

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>>;

    fn replay(&self, id: Uuid, finished: Timestamp) -> impl Future<Output = Result<Replay, JobsError>>;

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>>;

    fn pass(&self, time: Duration) -> impl Future<Output = Result<(), JobsError>>;

    fn maintain(&self) -> impl Future<Output = Result<(), JobsError>> { ready(Ok(())) }

    fn cancel(&self, _: Uuid) -> impl Future<Output = Result<Option<bool>, JobsError>> { ready(Ok(None)) }

    fn complete(&self, _: &Lease) -> impl Future<Output = Option<Result<bool, JobsError>>> { ready(None) }

    fn move_group(&self, _: Option<u64>) -> impl Future<Output = Result<GroupChange, JobsError>> { ready(Ok(GroupChange::Absent)) }

    fn status(&self, _: Uuid) -> impl Future<Output = Result<Option<JobStatus>, JobsError>> { ready(Ok(None)) }

    fn counts(&self) -> impl Future<Output = Result<Option<Counts>, JobsError>> { ready(Ok(None)) }
}

impl Store for MemoryQueue {
    const IS_RENEWED: bool = true;

    fn worker(&self, config: WorkerConfig) -> Worker { self.worker(config) }

    fn send(&self, job: &NewJob) -> impl Future<Output = Result<Uuid, JobsError>> { ready(Ok(self.send(job.clone()))) }

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>> { ready(self.signal(name.to_owned(), &payload)) }

    fn replay(&self, id: Uuid, finished: Timestamp) -> impl Future<Output = Result<Replay, JobsError>> { ready(Ok(self.replay(id, finished))) }

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>> { ready(Ok(self.dead_letters(NonZero::<u16>::MAX))) }

    fn cancel(&self, id: Uuid) -> impl Future<Output = Result<Option<bool>, JobsError>> { ready(Ok(Some(self.cancel(id)))) }

    fn status(&self, id: Uuid) -> impl Future<Output = Result<Option<JobStatus>, JobsError>> { ready(Ok(self.status(id))) }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> {
        time::advance(time).await;
        for _ in 0..16 {
            yield_now().await;
        }
        Ok(())
    }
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
    #[error("worker timed out waiting for a job")]
    Idle(#[from] Elapsed),
    #[error("worker returned {0:?} while waiting for a job")]
    Unworked(Box<WorkerEvent>),
    #[error("{0}")]
    Unlike(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn work(worker: &Worker) -> Result<Envelope, Failed> {
    let delivery = async {
        loop {
            match worker.poll(1).await? {
                WorkerEvent::Work(envelope) => break Ok(envelope),
                WorkerEvent::Cancel(_) => {}
                stopped @ WorkerEvent::Shutdown => break Err(Failed::Unworked(Box::new(stopped))),
            }
        }
    };
    timeout(Duration::from_secs(60), delivery).await?
}
