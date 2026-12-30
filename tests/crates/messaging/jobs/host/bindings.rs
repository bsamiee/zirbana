use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgPool, Postgres, Transaction};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_jobs::bindings::{ServeError, Source};
use zirbana_jobs::postgres::WorkerStatistics;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{JobStatus, JobsError, NewJob};
use zirbana_jobs_tests::postgres::{installed, local};
use zirbana_postgres_tests::{SharedServer, until};

use crate::bindings::{Client, Ending, Line, PATIENCE, Work};

// --- [FIXTURES] ------------------------------------------------------------------------

const QUEUE: &str = "uploads";

// --- [QUEUES]

struct Queue {
    server: SharedServer,
    pool: PgPool,
    worker: Value,
}

impl Queue {
    async fn open(purpose: &str, worker: Value) -> Result<Self, Box<dyn Error>> {
        let server = SharedServer::of_this_run()?;
        let pool = installed(&server, purpose, &[local(QUEUE)]).await?;
        Ok(Self { server, pool, worker })
    }

    async fn send(&self, number: u32) -> Result<Uuid, Box<dyn Error>> {
        let job = NewJob::new(&json!({ "n": number }))?.with_header("tenant".to_owned(), "acme".to_owned());
        Ok(Schema::default().queue(QUEUE).typed().send(&self.pool, &job).await?)
    }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { Schema::default().queue(QUEUE).status(&self.pool, id).await }

    async fn connect(&self) -> Result<(Client, Work), Box<dyn Error>> {
        let source = json!({ "url": self.pool.connect_options().to_url_lossy().as_str(), "name": QUEUE });
        Client::connect(&source, &self.worker, Source::open).await
    }

    async fn block(&self, client: &mut Client, work: &Work) -> Result<(Transaction<'static, Postgres>, String), Box<dyn Error>> {
        let mut blocker = self.pool.begin().await?;
        sqlx::query("LOCK TABLE jobs.job IN SHARE MODE").execute(&mut *blocker).await?;
        let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *blocker).await?;
        let blocked = format!("EXISTS (SELECT FROM pg_stat_activity WHERE query LIKE '%update_deliveries%' AND {holder} = ANY (pg_blocking_pids(pid)))");
        client.complete(work).await?;
        until(&self.pool, &blocked).await?;
        Ok((blocker, blocked))
    }

    async fn close(self) -> Result<(), Box<dyn Error>> { Ok(self.server.drop_database(&self.pool).await?) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(flavor = "local")]
async fn a_draining_worker_reports_its_job_until_it_settles_and_takes_no_other() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("draining", json!({ "grace_period": "10m" })).await?;
    let (id, waiting) = (queue.send(17).await?, queue.send(29).await?);
    let (mut client, work) = queue.connect().await?;
    assert_eq!(work, Work { id, delivery: work.delivery, attempt: 1, headers: BTreeMap::from([("tenant".to_owned(), "acme".to_owned())]), payload: json!({ "n": 17 }) });
    let draining = async || {
        let workers = Schema::default().queue(QUEUE).statistics(&queue.pool).await?.workers;
        Ok::<_, JobsError>(workers.into_iter().filter(|worker| worker.drain.is_some()).collect::<Vec<_>>())
    };
    let reported = async |handling: &[Uuid], settling: &[Uuid]| {
        let is_expected = |worker: &WorkerStatistics| {
            let holds_time = worker.drain.is_some_and(|drain| drain.handling_remaining.is_positive() && drain.remaining > drain.handling_remaining);
            worker.handling == handling && worker.settling == settling && holds_time
        };
        let reporting = async {
            while !matches!(draining().await?.as_slice(), [worker] if is_expected(worker)) {
                sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, JobsError>(())
        };
        Ok::<_, Box<dyn Error>>(timeout(PATIENCE, reporting).await.map_err(|_elapsed| format!("no worker reports that it handles {handling:?} and settles {settling:?}"))??)
    };
    client.end(Ending::ShutdownRequested).await?;
    reported(&[id], &[]).await?;
    let (blocker, _) = queue.block(&mut client, &work).await?;
    reported(&[], &[id]).await?;
    blocker.rollback().await?;
    assert_eq!(client.finish().await?, [Line::Shutdown], "a completion ends a grace period of ten minutes");
    assert_matches!(draining().await?.as_slice(), [], "workers that still drain");
    assert_matches!(queue.status(id).await?, Some(JobStatus::Completed { .. }));
    assert_eq!(queue.status(waiting).await?, Some(JobStatus::Pending { leased: false }), "the job behind it");
    queue.close().await
}

#[rstest]
#[case::client_gone(Ending::InputClosed, &[])]
#[case::stopped(Ending::Stopped, &[Line::Shutdown])]
#[tokio::test(flavor = "local")]
async fn a_completion_under_way_commits_though_its_worker_ends(#[case] ending: Ending, #[case] told: &[Line]) -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("settling", json!({})).await?;
    let id = queue.send(17).await?;
    let (mut client, work) = queue.connect().await?;
    let (blocker, _) = queue.block(&mut client, &work).await?;
    client.end(ending).await?;
    assert_eq!(queue.status(id).await?, Some(JobStatus::Pending { leased: true }), "a blocked completion keeps its lease");
    blocker.rollback().await?;
    assert_eq!(client.finish().await?, told);
    assert_matches!(queue.status(id).await?, Some(JobStatus::Completed { .. }));
    queue.close().await
}

#[tokio::test(flavor = "local")]
async fn a_completion_no_database_confirmed_fails_the_worker_and_leaves_the_job_to_a_retry() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("unconfirmed", json!({ "lease": "1s", "grace_period": "1ms" })).await?;
    queue.send(17).await?;
    let (mut client, work) = queue.connect().await?;
    let (blocker, blocked) = queue.block(&mut client, &work).await?;
    client.end(Ending::Stopped).await?;
    assert_eq!(client.remaining().await?, [Line::Shutdown]);
    let failure = client.serving.await?;
    assert_matches!(&failure, Err(ServeError::Worker(JobsError::IncompleteShutdown { leases, .. })) if leases.iter().map(|lease| lease.delivery).eq([work.delivery]));
    until(&queue.pool, format!("NOT {blocked}")).await?;
    blocker.rollback().await?;
    let (_client, retried) = queue.connect().await?;
    assert_eq!((retried.id, retried.attempt), (work.id, 2));
    queue.close().await
}
