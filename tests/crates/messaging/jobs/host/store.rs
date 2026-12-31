use core::{error::Error, num::NonZero, time::Duration};

use proptest::prelude::ProptestConfig;
use proptest::test_runner::TestRunner;
use rstest::rstest;
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueStorage, StreamStorage};
use zirbana_jobs::postgres::{Queue, QueueStatistics};
use zirbana_jobs::{DeadLetter, InitialPosition, JobStatus, JobsError, NewJob, Occurrence, Replay, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, stored};
use zirbana_postgres_tests::unique;

use super::MAIL;
use crate::delivery::History;
use crate::store::{RETENTION, Store, keeps_versions_and_schedules};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Stored<'server> {
    jobs: &'server Jobs,
    name: String,
    stream: Option<StreamStorage>,
}

impl<'server> Stored<'server> {
    async fn define(jobs: &'server Jobs, stream: Option<StreamStorage>) -> Result<Self, JobsError> {
        let name = unique("orders");
        let definition = QueueDefinition { location: QueueStorage { retention: RETENTION, stream }, ..stored(&name, stream) };
        jobs.schema().define(jobs.pool(), &definition).await.map(|()| Self { jobs, name, stream })
    }

    fn queue(&self) -> Queue<'_> { self.jobs.queue(&self.name) }
}

impl Store for Stored<'_> {
    fn window(&self) -> Option<usize> { self.stream.and_then(|stream| usize::try_from(stream.partition_size.get()).ok()) }

    fn worker(&self, config: WorkerConfig) -> Worker {
        match self.stream {
            Some(_) => self.jobs.postgres.stream(self.name.clone(), MAIL.to_owned(), InitialPosition::Start, config),
            None => self.jobs.worker(&self.name, config),
        }
    }

    async fn send(&self, job: &NewJob<usize>) -> Result<Uuid, JobsError> { self.queue().typed().send(self.jobs.pool(), job).await }

    async fn signal(&self, name: &str, payload: u32) -> Result<usize, JobsError> { self.queue().signal(self.jobs.pool(), name, &payload).await }

    async fn cancel(&self, id: Uuid) -> Result<bool, JobsError> { self.queue().cancel(self.jobs.pool(), id).await }

    async fn replay(&self, occurrence: Occurrence) -> Result<Replay, JobsError> { self.queue().replay(self.jobs.pool(), occurrence).await }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { self.queue().status(self.jobs.pool(), id).await }

    async fn dead_letters(&self) -> Result<Vec<DeadLetter>, JobsError> { self.queue().dead_letters(self.jobs.pool(), NonZero::<u16>::MAX.into()).await }

    async fn statistics(&self) -> Result<Option<QueueStatistics>, JobsError> { Ok(self.queue().statistics(self.jobs.pool()).await?.queues.into_iter().next()) }

    async fn route_to_version(&self, version: &str) -> Result<bool, JobsError> { Ok(self.queue().route_to_version(self.jobs.pool(), version, self.stream.map(|_| MAIL)).await? > 0) }

    async fn pass(&self, time: Duration) -> Result<(), JobsError> { Ok(self.jobs.age(time).await?) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_queue(64, None)]
#[case::a_consumer_group(48, Some(StreamStorage { partition_size: const { NonZero::new(4).unwrap() }, max_bytes: None }))]
fn a_store_in_postgresql_ends_each_job_once(#[case] cases: u32, #[case] stream: Option<StreamStorage>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let _context = runtime.enter();
    let jobs = runtime.block_on(Jobs::of(&[]))?;
    let config = ProptestConfig { max_shrink_iters: 128, max_shrink_time: 20_000, ..ProptestConfig::with_cases(cases) };
    TestRunner::new(config).run(&History::drawn(), |history| runtime.block_on(async { history.ends_each_job_once(&Stored::define(&jobs, stream).await?).await }))?;
    Ok(())
}

#[tokio::test]
async fn runs_keep_their_version_and_missed_times_are_sent_once_in_postgresql() -> Result<(), Box<dyn Error>> {
    keeps_versions_and_schedules(&Stored::define(&Jobs::of(&[]).await?, None).await?).await
}

#[tokio::test]
async fn a_store_whose_server_lost_months_counts_on_in_hours_alone() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[]).await?;
    jobs.execute("UPDATE jobs.installation SET clock_read_at = clock_timestamp() + interval '200 days'").await?;
    jobs.schema().maintain(jobs.pool()).await?;
    let ahead = "SELECT clock_offset > interval '199 days', extract(day FROM clock_offset)::int FROM jobs.installation";
    assert_eq!(sqlx::query_as::<_, (bool, i32)>(ahead).fetch_one(jobs.pool()).await?, (true, 0), "how far the store is ahead, and the calendar days in it");
    Ok(())
}
