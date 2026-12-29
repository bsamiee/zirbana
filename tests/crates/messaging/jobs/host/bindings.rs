use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgPool, Postgres, Transaction};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, duplex, split};
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_jobs::bindings::{ServeError, protocol, serve};
use zirbana_jobs::postgres::DrainingWorker;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetterCause, JobStatus, JobsError, NewJob};
use zirbana_jobs_tests::postgres::{installed, local};
use zirbana_postgres_tests::{SharedServer, until};

use crate::decode;

// --- [FIXTURES] ------------------------------------------------------------------------

const QUEUE: &str = "uploads";
const PATIENCE: Duration = Duration::from_secs(30);

// --- [MESSAGES]

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Line {
    Work(Work),
    Answer { delivery: Uuid, request: u32, value: Answer },
    Refused { delivery: Uuid, request: u32 },
    Cancel { delivery: Uuid, reason: String },
    Revoke { delivery: Uuid, reason: String },
    Shutdown,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Work {
    id: Uuid,
    delivery: Uuid,
    attempt: u32,
    headers: BTreeMap<String, String>,
    payload: Value,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    Opened { key: Uuid, unknown: bool, receipt: Option<String> },
    Recorded(Value),
}

// --- [CLIENTS]

#[derive(Debug, Clone, Copy)]
enum Ending {
    InputClosed,
    ShutdownRequested,
    Stopped,
}

struct Client {
    serving: JoinHandle<Result<(), ServeError>>,
    stop: CancellationToken,
    requests: WriteHalf<DuplexStream>,
    responses: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl Client {
    async fn send(&mut self, request: &Value) -> io::Result<()> { self.requests.write_all(format!("{request}\n").as_bytes()).await }

    async fn call(&mut self, work: &Work, request: u32, action: &Value) -> Result<Line, Box<dyn Error>> {
        self.send(&json!({ "call": { "delivery": work.delivery, "request": request, "action": action } })).await?;
        self.read().await
    }

    async fn complete(&mut self, work: &Work) -> io::Result<()> { self.send(&json!({ "complete": { "delivery": work.delivery, "outcome": "completed" } })).await }

    async fn end(&mut self, ending: Ending) -> io::Result<()> {
        match ending {
            Ending::InputClosed => self.requests.shutdown().await,
            Ending::ShutdownRequested => self.send(&json!("shutdown")).await,
            Ending::Stopped => {
                self.stop.cancel();
                Ok(())
            }
        }
    }

    async fn read(&mut self) -> Result<Line, Box<dyn Error>> {
        match timeout(PATIENCE, self.responses.next_line()).await?? {
            Some(line) => Ok(decode(&line)?),
            None => Err(format!("the worker ended with {:?}", (&mut self.serving).await).into()),
        }
    }

    async fn remaining(&mut self) -> Result<Vec<Line>, Box<dyn Error>> {
        let mut lines = Vec::new();
        while let Some(line) = timeout(PATIENCE, self.responses.next_line()).await?? {
            lines.push(decode(&line)?);
        }
        Ok(lines)
    }

    async fn finish(mut self) -> Result<Vec<Line>, Box<dyn Error>> {
        let lines = self.remaining().await?;
        self.serving.await??;
        Ok(lines)
    }
}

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
        Ok(Schema::default().send(&self.pool, QUEUE, &job).await?)
    }

    async fn status(&self, id: Uuid) -> Result<Option<JobStatus>, JobsError> { Schema::default().status(&self.pool, QUEUE, id).await }

    async fn connect(&self) -> Result<(Client, Work), Box<dyn Error>> {
        let (engine, app) = duplex(1 << 16);
        let ((input, output), (responses, requests), stop) = (split(engine), split(app), CancellationToken::new());
        let serving = spawn_local(serve(input, output, stop.clone().cancelled_owned()));
        let mut client = Client { serving, stop, requests, responses: BufReader::new(responses).lines() };
        let source = json!({ "url": self.pool.connect_options().to_url_lossy().as_str(), "name": QUEUE });
        client.send(&json!({ "protocol": protocol(), "source": source, "worker": self.worker })).await?;
        match client.read().await? {
            Line::Work(work) => Ok((client, work)),
            other => Err(format!("expected a job, got {other:?}").into()),
        }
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

// --- [CALLS]

#[rstest]
#[case::reservation(None, |key| Answer::Opened { key, unknown: true, receipt: None })]
#[case::receipt(Some(json!({ "record": { "receipt": "r-41" } })), |key| Answer::Opened { key, unknown: true, receipt: Some("r-41".to_owned()) })]
#[case::result(Some(json!({ "record": { "result": 41 } })), |_| Answer::Recorded(json!(41)))]
#[tokio::test(flavor = "local")]
async fn the_next_attempt_learns_what_a_lost_client_saved_of_a_charge(#[case] saved: Option<Value>, #[case] known: fn(Uuid) -> Answer) -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("effects", json!({ "retry": { "initial": "1ms" } })).await?;
    queue.send(17).await?;
    let open = json!({ "open": { "operation": { "effect": { "name": "charge" } } } });
    let (mut first, work) = queue.connect().await?;
    let key = match first.call(&work, 1, &open).await? {
        Line::Answer { value: Answer::Opened { key, unknown: false, receipt: None }, .. } => Ok(key),
        other => Err(format!("expected a new reservation, got {other:?}")),
    }?;
    if let Some(record) = &saved {
        assert_eq!(first.call(&work, 1, record).await?, Line::Answer { delivery: work.delivery, request: 1, value: known(key) }, "the answer to {record}");
    }
    first.end(Ending::InputClosed).await?;
    assert_eq!(first.finish().await?, Vec::<Line>::new());
    let (mut second, retried) = queue.connect().await?;
    assert_eq!(second.call(&retried, 1, &open).await?, Line::Answer { delivery: retried.delivery, request: 1, value: known(key) }, "attempt {}", retried.attempt);
    queue.close().await
}

#[tokio::test(flavor = "local")]
async fn a_client_that_did_not_end_a_step_can_neither_commit_nor_complete_its_job() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("unended", json!({ "retry": { "attempts": 1 } })).await?;
    let id = queue.send(17).await?;
    let (mut client, work) = queue.connect().await?;
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": { "step": { "name": "charge" } } } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    assert_matches!(client.call(&work, 1, &json!({ "record": { "result": 41 } })).await?, Line::Answer { value: Answer::Recorded(_), .. });
    assert_eq!(client.call(&work, 2, &json!({ "open": { "operation": "completion" } })).await?, Line::Refused { delivery: work.delivery, request: 2 });
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_matches!(queue.status(id).await?, Some(JobStatus::Failed { cause: DeadLetterCause::Attempts, .. }));
    queue.close().await
}

// --- [CANCELLATION]

#[tokio::test(flavor = "local")]
async fn a_client_asked_to_end_records_and_completes_within_its_grace_period() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("grace", json!({ "timeout": "1ms", "grace_period": "10m" })).await?;
    let id = queue.send(17).await?;
    let (mut client, work) = queue.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: "timeout".to_owned() });
    assert_matches!(client.call(&work, 1, &json!({ "open": { "operation": { "step": { "name": "charge" } } } })).await?, Line::Answer { value: Answer::Opened { .. }, .. });
    assert_eq!(client.call(&work, 1, &json!({ "record": { "result": 41 } })).await?, Line::Answer { delivery: work.delivery, request: 1, value: Answer::Recorded(json!(41)) });
    client.send(&json!({ "end": { "delivery": work.delivery, "request": 1 } })).await?;
    client.complete(&work).await?;
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_matches!(queue.status(id).await?, Some(JobStatus::Completed { .. }));
    queue.close().await
}

#[tokio::test(flavor = "local")]
async fn a_call_after_the_timeout_ends_with_the_lease_when_another_took_the_job() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("revoked", json!({ "timeout": "1ms", "grace_period": "10m" })).await?;
    let id = queue.send(17).await?;
    let (mut client, work) = queue.connect().await?;
    assert_eq!(client.read().await?, Line::Cancel { delivery: work.delivery, reason: "timeout".to_owned() });
    assert!(Schema::default().cancel(&queue.pool, QUEUE, id).await?, "the job is open");
    let step = json!({ "open": { "operation": { "step": { "name": "charge" } } } });
    assert_eq!(client.call(&work, 1, &step).await?, Line::Revoke { delivery: work.delivery, reason: "lost".to_owned() });
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    queue.close().await
}

#[tokio::test(flavor = "local")]
async fn a_client_that_outstays_its_timeout_is_asked_to_end_and_then_loses_its_lease() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("outstayed", json!({ "timeout": "1ms", "grace_period": "100ms", "retry": { "attempts": 1 } })).await?;
    let id = queue.send(17).await?;
    let (mut client, Work { delivery, .. }) = queue.connect().await?;
    let told = [client.read().await?, client.read().await?];
    assert_eq!(told, [Line::Cancel { delivery, reason: "timeout".to_owned() }, Line::Revoke { delivery, reason: "timeout".to_owned() }]);
    client.end(Ending::ShutdownRequested).await?;
    assert_eq!(client.finish().await?, [Line::Shutdown]);
    assert_matches!(queue.status(id).await?, Some(JobStatus::Failed { cause: DeadLetterCause::Attempts, .. }));
    queue.close().await
}

// --- [ENDINGS]

#[rstest]
#[case::client_gone(Ending::InputClosed, "8s", 2)]
#[case::shutdown_requested(Ending::ShutdownRequested, "1ms", 1)]
#[case::stopped(Ending::Stopped, "1ms", 1)]
#[tokio::test(flavor = "local")]
async fn a_lost_client_spends_the_attempt_that_a_shutdown_gives_back(#[case] ending: Ending, #[case] grace: &str, #[case] next: u32) -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("endings", json!({ "grace_period": grace, "retry": { "initial": "1ms" } })).await?;
    queue.send(17).await?;
    let (mut client, Work { delivery, .. }) = queue.connect().await?;
    client.end(ending).await?;
    let told = match ending {
        Ending::InputClosed => Vec::new(),
        Ending::ShutdownRequested | Ending::Stopped => vec![Line::Revoke { delivery, reason: "shutdown".to_owned() }, Line::Shutdown],
    };
    assert_eq!(client.finish().await?, told, "{ending:?}");
    let (_client, work) = queue.connect().await?;
    assert_eq!(work.attempt, next, "the attempt after {ending:?}");
    queue.close().await
}

#[tokio::test(flavor = "local")]
async fn a_draining_worker_reports_its_job_until_it_settles_and_takes_no_other() -> Result<(), Box<dyn Error>> {
    let queue = Queue::open("draining", json!({ "grace_period": "10m" })).await?;
    let (id, waiting) = (queue.send(17).await?, queue.send(29).await?);
    let (mut client, work) = queue.connect().await?;
    assert_eq!(work, Work { id, delivery: work.delivery, attempt: 1, headers: BTreeMap::from([("tenant".to_owned(), "acme".to_owned())]), payload: json!({ "n": 17 }) });
    let draining = async || Ok::<_, JobsError>(Schema::default().statistics_for(&queue.pool, QUEUE).await?.draining_workers);
    let reported = async |handling: &[Uuid], settling: &[Uuid]| {
        let is_expected = |worker: &DrainingWorker| {
            let holds_time = worker.handling_remaining.is_positive() && worker.shutdown_remaining > worker.handling_remaining;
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
