use core::{error::Error, future::ready, num::NonZero, time::Duration};

use futures::future::join_all;
use jiff::{Timestamp, tz::Offset};
use tokio::task::yield_now;
use tokio::time::{advance, timeout};
use uuid::Uuid;
use zirbana_jobs::postgres::QueueStatistics;
use zirbana_jobs::{Cron, DeadLetter, JobStatus, JobsError, MemoryQueue, MissedTimes, NewJob, Occurrence, Outcome, PositiveDuration, Replay, Schedule, ScheduleError, Worker, WorkerConfig};
use zirbana_jobs_tests::work;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_hours(24);
pub(crate) const RETENTION: PositiveDuration = PositiveDuration::new(Duration::from_hours(365 * 24)).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Store {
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

pub(crate) async fn keeps_versions_and_schedules(store: &impl Store) -> Result<(), Box<dyn Error>> {
    sends_missed_times_once(store).await?;
    keeps_runs_with_their_version(store).await
}

async fn keeps_runs_with_their_version(store: &impl Store) -> Result<(), Box<dyn Error>> {
    let lease = const { PositiveDuration::new(Duration::from_secs(4)).unwrap() };
    let worker = |version: Option<&str>| store.worker(WorkerConfig { version: version.map(str::to_owned), lease, ..WorkerConfig::default() });
    let [older, newer, plain] = [Some("v1"), Some("v2"), None].map(worker);
    let id = store.send(&NewJob::new(&0)?).await?;
    let again = || Outcome::Retry { delay: Some(Duration::ZERO), reason: None };
    let mut started = work(&older).await?;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await.map_err(JobsError::from)?;
    started.complete(again()).await?;
    for other in [&newer, &plain] {
        let unexpected = timeout(Duration::from_millis(200), work(other)).await;
        assert!(unexpected.is_err(), "{unexpected:?} went to a worker of another version while v1 lives");
    }
    let resumed = work(&older).await?;
    assert_eq!((resumed.envelope().lease.id, resumed.envelope().lease.attempt.get()), (id, 2), "the run returns to its version");
    assert_eq!([store.route_to_version("v2").await?, store.route_to_version("v2").await?], [true, false], "whether the started run changes its version");
    resumed.complete(again()).await?;
    let routed = work(&newer).await?;
    assert_eq!((routed.envelope().lease.id, routed.envelope().lease.attempt.get()), (id, 3), "v2 takes the run it was given while v1 lives");
    routed.complete(again()).await?;
    newer.close().await?;
    let mut adopted = work(&plain).await?;
    assert_eq!((adopted.envelope().lease.id, adopted.envelope().lease.attempt.get()), (id, 4), "any worker takes the run once the last worker of v2 has ended");
    assert_eq!(adopted.step("charge", async |_| Ok::<_, JobsError>(4)).await.map_err(JobsError::from)?, 1, "the worker that took the run over reads the recorded charge");
    adopted.complete(Outcome::Completed).await?;
    for number in 1..3 {
        store.send(&NewJob::new(&number)?).await?;
    }
    for live in [&older, &worker(Some("v2"))] {
        work(live).await?.complete(Outcome::Completed).await?;
    }
    Ok(())
}

async fn sends_missed_times_once(store: &impl Store) -> Result<(), Box<dyn Error>> {
    let hour = Timestamp::now().as_second().div_euclid(3_600);
    let ago = |hours: i64| Timestamp::constant((hour - hours) * 3_600, 0);
    let daily = |hours: &[i64]| {
        let hours = hours.iter().map(|&hours| Offset::UTC.to_datetime(ago(hours)).hour().to_string()).collect::<Vec<_>>();
        let cron = format!("0 {} * * *", hours.join(",")).parse::<Cron>()?;
        Ok::<_, ScheduleError>(WorkerConfig { schedules: vec![Schedule { missed: MissedTimes::All, name: "digest".to_owned(), ..cron.into() }], ..WorkerConfig::default() })
    };
    let first = store.worker(daily(&[5])?);
    let initial = work(&first).await?;
    assert_eq!(initial.envelope().decode::<Timestamp>()?, ago(5), "a new name starts at its latest past time");
    initial.complete(Outcome::Completed).await?;
    first.close().await?;

    let config = daily(&[4, 3, 2])?;
    let sent = async |replica: Worker| {
        let mut times = Vec::new();
        while let Some(job) = timeout(Duration::from_secs(1), work(&replica)).await.ok().transpose()? {
            times.push(job.envelope().decode::<Timestamp>()?);
            job.complete(Outcome::Completed).await?;
        }
        replica.close().await?;
        Ok::<_, JobsError>(times)
    };
    let replicas = [(); 4].map(|()| store.worker(config.clone()));
    let mut times = join_all(replicas.map(sent)).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    times.sort_unstable();
    assert_eq!(times, [ago(4), ago(3), ago(2)], "times that four replicas sent between them after the cron expression changed");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn runs_keep_their_version_and_missed_times_are_sent_once_in_memory() -> Result<(), Box<dyn Error>> { keeps_versions_and_schedules(&MemoryQueue::new(PositiveDuration::week())).await }
