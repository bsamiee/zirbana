use core::{error::Error, num::NonZero, time::Duration};

use proptest::prelude::ProptestConfig;
use proptest::test_runner::TestRunner;
use rstest::rstest;
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, QueueStorage, StreamStorage};
use zirbana_jobs::postgres::{Queue, QueueStatistics};
use zirbana_jobs::{DeadLetter, InitialPosition, JobStatus, JobsError, NewJob, Occurrence, Postgres, Replay, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::local;
use zirbana_jobs_tests::schedules::replicas_send_missed_times_once;
use zirbana_jobs_tests::versions::runs_stay_with_their_version_while_one_of_its_workers_lives;
use zirbana_jobs_tests::{History, RETENTION, Store};
use zirbana_postgres_tests::unique;

use super::{Jobs, MAIL, ORDERS};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Stored {
    jobs: Postgres,
    name: String,
    stream: Option<StreamStorage>,
}

impl Stored {
    fn queue(&self) -> Queue<'_> { self.jobs.schema().queue(&self.name) }
}

impl Store for Stored {
    fn window(&self) -> Option<usize> { self.stream.and_then(|stream| usize::try_from(stream.partition_size.get()).ok()) }

    fn worker(&self, config: WorkerConfig) -> Worker {
        match self.stream {
            Some(_) => self.jobs.stream(self.name.clone(), MAIL.to_owned(), InitialPosition::Start, config),
            None => self.jobs.queue(self.name.clone(), config),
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

    async fn pass(&self, time: Duration) -> Result<(), JobsError> {
        let mut alone = self.jobs.pool().begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('jobs.maintain', 0))").execute(&mut *alone).await?;
        sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + $1").bind(time).execute(&mut *alone).await?;
        self.jobs.schema().maintain(&mut *alone).await?;
        Ok(alone.commit().await?)
    }

    async fn outlast_retention(&self) -> Result<(), JobsError> {
        let aging = sqlx::query("UPDATE jobs.job SET finished_at = finished_at - $2 WHERE queue = $1 AND finished_at IS NOT NULL").bind(&self.name).bind(RETENTION.get());
        aging.execute(self.jobs.pool()).await?;
        self.pass(Duration::ZERO).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_queue(64, None)]
#[case::a_consumer_group(48, Some(StreamStorage { partition_size: const { NonZero::new(4).unwrap() }, max_bytes: None }))]
fn a_store_in_postgresql_ends_each_job_once(#[case] cases: u32, #[case] stream: Option<StreamStorage>) -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let _context = runtime.enter();
    let Jobs { postgres: jobs, database: _database } = runtime.block_on(Jobs::of(&[]))?;
    let config = ProptestConfig { max_shrink_iters: 128, max_shrink_time: 20_000, ..ProptestConfig::with_cases(cases) };
    TestRunner::new(config).run(&History::drawn(), |history| {
        let store = Stored { jobs: jobs.clone(), name: unique("history"), stream };
        let location = QueueLocation::Local(QueueStorage { retention: RETENTION, stream });
        runtime.block_on(async {
            jobs.schema().define(jobs.pool(), &QueueDefinition { location, ..local(&store.name) }).await?;
            history.ends_each_job_once(&store).await
        })
    })?;
    Ok(())
}

#[tokio::test]
async fn started_runs_stay_with_their_version_and_new_jobs_go_to_any_worker() -> Result<(), Box<dyn Error>> {
    let Jobs { postgres, database: _database } = Jobs::of(&[local(ORDERS)]).await?;
    runs_stay_with_their_version_while_one_of_its_workers_lives(&Stored { jobs: postgres, name: ORDERS.to_owned(), stream: None }).await
}

#[tokio::test]
async fn replicas_send_each_missed_time_once() -> Result<(), Box<dyn Error>> {
    let Jobs { postgres, database: _database } = Jobs::of(&[local(ORDERS)]).await?;
    replicas_send_missed_times_once(&Stored { jobs: postgres, name: ORDERS.to_owned(), stream: None }).await
}

#[tokio::test]
async fn a_store_whose_server_lost_months_counts_on_in_hours_alone() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[]).await?;
    jobs.database.execute("UPDATE jobs.installation SET clock_read_at = clock_timestamp() + interval '200 days'").await?;
    jobs.schema().maintain(jobs.pool()).await?;
    let ahead = "SELECT clock_offset > interval '199 days', extract(day FROM clock_offset)::int FROM jobs.installation";
    assert_eq!(sqlx::query_as::<_, (bool, i32)>(ahead).fetch_one(jobs.pool()).await?, (true, 0), "how far the store is ahead, and the calendar days in it");
    Ok(())
}
