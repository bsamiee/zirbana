use core::{future::ready, num::NonZero, time::Duration};

use tokio::task::yield_now;
use tokio::time::{advance, timeout};
use uuid::Uuid;
use zirbana_jobs::postgres::QueueStatistics;
use zirbana_jobs::{DeadLetter, Delivery, JobStatus, JobsError, MemoryQueue, NewJob, Occurrence, PositiveDuration, Replay, Worker, WorkerConfig};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_hours(24);
pub const RETENTION: PositiveDuration = PositiveDuration::new(Duration::from_hours(365 * 24)).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Store {
    const HOLDS: Duration = LEASE;

    fn window(&self) -> Option<usize> { None }

    fn worker(&self, config: WorkerConfig) -> Worker;

    fn send(&self, job: &NewJob<usize>) -> impl Future<Output = Result<Uuid, JobsError>>;

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>>;

    fn cancel(&self, id: Uuid) -> impl Future<Output = Result<bool, JobsError>>;

    fn replay(&self, occurrence: Occurrence) -> impl Future<Output = Result<Replay, JobsError>>;

    fn status(&self, id: Uuid) -> impl Future<Output = Result<Option<JobStatus>, JobsError>>;

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>>;

    fn route_to_version(&self, version: &str) -> impl Future<Output = Result<bool, JobsError>>;

    fn statistics(&self) -> impl Future<Output = Result<Option<QueueStatistics>, JobsError>> { ready(Ok(None)) }

    fn pass(&self, time: Duration) -> impl Future<Output = Result<(), JobsError>>;

    fn outlast_retention(&self) -> impl Future<Output = Result<(), JobsError>> { self.pass(RETENTION.get()) }
}

impl Store for MemoryQueue {
    const HOLDS: Duration = Duration::MAX;

    fn worker(&self, config: WorkerConfig) -> Worker { self.worker(config) }

    fn send(&self, job: &NewJob<usize>) -> impl Future<Output = Result<Uuid, JobsError>> { ready(Ok(self.send(job.clone()))) }

    fn signal(&self, name: &str, payload: u32) -> impl Future<Output = Result<usize, JobsError>> { ready(self.signal(name.to_owned(), &payload)) }

    fn cancel(&self, id: Uuid) -> impl Future<Output = Result<bool, JobsError>> { ready(Ok(self.cancel(id))) }

    fn replay(&self, occurrence: Occurrence) -> impl Future<Output = Result<Replay, JobsError>> { ready(Ok(self.replay(occurrence))) }

    fn status(&self, id: Uuid) -> impl Future<Output = Result<Option<JobStatus>, JobsError>> { ready(Ok(self.status(id))) }

    fn dead_letters(&self) -> impl Future<Output = Result<Vec<DeadLetter>, JobsError>> { ready(Ok(self.dead_letters(NonZero::<u16>::MAX.into()))) }

    fn route_to_version(&self, version: &str) -> impl Future<Output = Result<bool, JobsError>> { ready(Ok(self.route_to_version(version) > 0)) }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> {
        for length in [time, Duration::from_millis(1)] {
            advance(length).await;
            for _ in 0..16 {
                yield_now().await;
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn work(worker: &Worker) -> Result<Delivery<'static>, JobsError> {
    let polled = timeout(Duration::from_secs(60), worker.poll(1)).await.map_err(|_late| JobsError::UnsupportedOperation { operation: "hand a job over within a minute" });
    polled??.ok_or(JobsError::WorkerStopped { source: None })
}
