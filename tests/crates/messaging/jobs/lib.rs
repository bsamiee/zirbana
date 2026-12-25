use core::future::ready;
use core::time::Duration;

use tokio::time::error::Elapsed;
use tokio::time::{self, timeout};
use zirbana_jobs::{DeadLetter, Envelope, JobStatus, JobsError, Lease, MemoryQueue, NewJob, Replay, ScheduleError, Worker, WorkerConfig, WorkerEvent};

// --- [MODULES] -------------------------------------------------------------------------

mod commands;
mod comparison;
mod model;
pub mod schedules;

pub use commands::{Chosen, Command, commands};
pub use comparison::follows;
pub use model::Counts;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Store {
    const IS_STREAM: bool = false;
    const ANSWERS_SENDERS: bool = true;
    const LAPSED_LEASES_HOLD: bool = true;
    const LEASE_SCAN: usize = 4;

    fn worker(&self, config: WorkerConfig) -> Worker;

    fn send(&self, job: &NewJob) -> impl Future<Output = Result<String, JobsError>>;

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>>;

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, JobsError>>;

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>>;

    fn pass(&self, time: Duration) -> impl Future<Output = Result<(), JobsError>>;

    fn maintain(&self) -> impl Future<Output = Result<(), JobsError>> { ready(Ok(())) }

    fn cancel(&self, _: &str) -> impl Future<Output = Result<Option<bool>, JobsError>> { ready(Ok(None)) }

    fn complete(&self, _: &Lease) -> impl Future<Output = Option<Result<bool, JobsError>>> { ready(None) }

    fn move_group(&self, _: Option<u64>) -> impl Future<Output = Result<bool, JobsError>> { ready(Ok(false)) }

    fn status(&self, _: &str) -> impl Future<Output = Result<Option<JobStatus>, JobsError>> { ready(Ok(None)) }

    fn counts(&self) -> impl Future<Output = Result<Option<Counts>, JobsError>> { ready(Ok(None)) }
}

impl Store for MemoryQueue {
    const LAPSED_LEASES_HOLD: bool = false;
    const LEASE_SCAN: usize = usize::MAX;

    fn worker(&self, config: WorkerConfig) -> Worker { self.worker(config) }

    fn send(&self, job: &NewJob) -> impl Future<Output = Result<String, JobsError>> { ready(Ok(self.send(job.clone()))) }

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>> { ready(self.signal(name.to_owned(), &payload)) }

    fn replay(&self, id: &str) -> impl Future<Output = Result<Replay, JobsError>> { ready(Ok(self.replay(id))) }

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>> { ready(Ok(self.dead_letters())) }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> {
        time::advance(time).await;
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
    #[error("a worker had no work to hand over")]
    Idle(#[from] Elapsed),
    #[error("a worker answered {0:?} in place of work")]
    Unworked(Box<WorkerEvent>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn work(worker: &Worker) -> Result<Envelope, Failed> {
    let handed = async {
        loop {
            match worker.poll(1).await? {
                WorkerEvent::Work(envelope) => break Ok(envelope),
                WorkerEvent::Cancel(_) => {}
                stopped @ WorkerEvent::Shutdown => break Err(Failed::Unworked(Box::new(stopped))),
            }
        }
    };
    timeout(Duration::from_secs(60), handed).await?
}
