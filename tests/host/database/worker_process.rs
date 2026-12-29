use core::assert_matches;
use core::cell::Cell;
use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgExecutor, PgPool, Postgres, Transaction};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_jobs::bindings::protocol;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetterCause, EffectOutcome, JobStatus, JobsError, NewJob, Outcome, PositiveDuration, StepError, WorkerConfig};

use super::queue::{installed, local};
use crate::support::shared;

// --- [FIXTURES] ------------------------------------------------------------------------

const QUEUE: &str = "uploads";
const PROCESS: &str = "worker-process";
const ANSWER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Lease {
    id: String,
    delivery: String,
    attempt: i32,
}

impl Lease {
    fn receipt(&self, disposition: &str) -> (String, String, String) { (self.id.clone(), self.delivery.clone(), disposition.to_owned()) }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Event {
    Work {
        #[serde(flatten)]
        lease: Lease,
        headers: BTreeMap<String, String>,
        payload: Value,
    },
    Cancel {
        #[serde(flatten)]
        lease: Lease,
        reason: String,
    },
    Recorded {
        effect: Option<Reservation>,
        result: Option<Uuid>,
    },
    Refused {
        delivery: String,
        request: u32,
    },
    Shutdown,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Reservation {
    key: Uuid,
    unknown: bool,
    receipt: Option<Uuid>,
}

#[derive(Debug, Clone, Copy)]
enum ChargeStage {
    Reserved,
    CancelledDuringLookup,
    Accepted,
    ReceiptSaved,
    ResultSaved,
}

#[derive(Debug, Clone, Copy)]
enum Interruption {
    Disconnect,
    Request,
    Terminate,
}

struct Worker {
    child: Child,
    output: BufReader<ChildStdout>,
    lease: Lease,
}

async fn write(child: &mut Child, message: &Value) -> io::Result<()> {
    let input = child.stdin.as_mut().ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
    input.write_all(format!("{message}\n").as_bytes()).await
}

async fn read(output: &mut BufReader<ChildStdout>) -> Result<Event, Box<dyn Error>> {
    let mut line = String::new();
    timeout(ANSWER, output.read_line(&mut line)).await??;
    Ok(decoded(&line)?)
}

impl Worker {
    async fn ask(&mut self, fields: &Value) -> Result<Event, Box<dyn Error>> {
        write(&mut self.child, &json!({ "ask": fields })).await?;
        read(&mut self.output).await
    }

    async fn decoded(&mut self, request: u32) -> io::Result<()> { write(&mut self.child, &json!({ "decoded": { "delivery": self.lease.delivery, "request": request } })).await }

    async fn complete(&mut self) -> io::Result<()> { write(&mut self.child, &json!({ "complete": { "id": self.lease.id, "delivery": self.lease.delivery, "outcome": "completed" } })).await }

    async fn interrupt(&mut self, interruption: Interruption) -> io::Result<()> {
        match interruption {
            Interruption::Disconnect => self.child.stdin = None,
            Interruption::Request => write(&mut self.child, &json!("shutdown")).await?,
            Interruption::Terminate => {
                let process = self.child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("worker exited before SIGTERM"))?;
                kill_process(process, Signal::TERM)?;
            }
        }
        Ok(())
    }

    async fn exit(&mut self) -> Result<(Vec<Event>, ExitCode), Box<dyn Error>> {
        let mut frames = String::new();
        let exiting = async {
            self.output.read_to_string(&mut frames).await?;
            self.child.wait().await
        };
        let bound = WorkerConfig::default().lease.get() + WorkerConfig::default().grace_period.get() + Duration::from_secs(20);
        match timeout(bound, exiting).await {
            Ok(status) => Ok((frames.lines().map(decoded).collect::<Result<_, _>>()?, ExitCode::try_from(status?).map_err(io::Error::other)?)),
            Err(_) => {
                self.child.kill().await?;
                Err(io::Error::new(io::ErrorKind::TimedOut, format!("worker holding {:?} did not exit in {bound:?}, received {frames:?}", self.lease)).into())
            }
        }
    }
}

struct Job<'pool> {
    pool: &'pool PgPool,
    options: &'pool Value,
    id: String,
    headers: BTreeMap<String, String>,
    payload: Value,
}

impl<'pool> Job<'pool> {
    async fn send(pool: &'pool PgPool, options: &'pool Value, number: u32) -> Result<Self, Box<dyn Error>> {
        let payload = json!({ "n": number });
        let message = NewJob::new(&payload)?.with_header("tenant".to_owned(), "acme".to_owned());
        Ok(Self { pool, options, id: Schema::default().send(pool, QUEUE, &message).await?.to_string(), headers: message.headers, payload })
    }

    async fn state(&self) -> Result<(String, i32, Option<String>), sqlx::Error> {
        sqlx::query_as("SELECT coalesce(outcome::text, 'waiting'), attempt, delivery::text FROM jobs.job WHERE id = $1::uuid").bind(&self.id).fetch_one(self.pool).await
    }

    async fn worker(&self, attempt: i32) -> Result<Worker, Box<dyn Error>> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(["internal", "work"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let mut output = BufReader::new(child.stdout.take().ok_or_else(|| io::Error::other("worker has no stdout"))?);
        write(&mut child, self.options).await?;
        let event = read(&mut output).await?;
        let (state, count, delivery) = self.state().await?;
        assert_eq!((state.as_str(), count), ("waiting", attempt), "PostgreSQL lease for {event:?}");
        let lease = Lease { id: self.id.clone(), delivery: delivery.ok_or_else(|| io::Error::other(format!("no delivery for {event:?}")))?, attempt };
        assert_eq!(event, Event::Work { lease: lease.clone(), headers: self.headers.clone(), payload: self.payload.clone() }, "work for the published job");
        Ok(Worker { child, output, lease })
    }

    async fn finish(&self, attempt: i32) -> Result<Lease, Box<dyn Error>> {
        let mut worker = self.worker(attempt).await?;
        worker.complete().await?;
        worker.interrupt(Interruption::Request).await?;
        assert_eq!(worker.exit().await?, (vec![Event::Shutdown], ExitCode::Ok), "finishing {:?}", worker.lease);
        assert_eq!(self.state().await?, ("done".to_owned(), attempt, None), "completed {:?}", worker.lease);
        Ok(worker.lease)
    }

    async fn recover(&self, lost: &Lease) -> Result<(), Box<dyn Error>> {
        let recovered = self.finish(lost.attempt + 1).await?;
        assert_ne!(lost.delivery, recovered.delivery, "a new attempt needs a fresh token");
        assert_eq!(settlements(self.pool).await?, BTreeSet::from([recovered.receipt("done")]), "only the replacement settles");
        Ok(())
    }

    async fn block(&self, worker: &mut Worker) -> Result<Transaction<'static, Postgres>, Box<dyn Error>> {
        const WAITING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE application_name = $1 AND $2 = ANY (pg_blocking_pids(pid)))";
        let mut blocker = self.pool.begin().await?;
        sqlx::query("LOCK TABLE jobs.job IN SHARE MODE").execute(&mut *blocker).await?;
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *blocker).await?;
        worker.complete().await?;
        let observed = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(WAITING).bind(PROCESS).bind(holder).fetch_one(self.pool));
        assert!(timeout(ANSWER, observed.try_any(ready)).await??, "PostgreSQL must block the settlement of {:?}", worker.lease);
        Ok(blocker)
    }

    async fn unblock(&self, blocker: Transaction<'_, Postgres>) -> Result<(), Box<dyn Error>> {
        const LEFT: &str = "SELECT NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1)";
        let observed = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(LEFT).bind(PROCESS).fetch_one(self.pool));
        assert!(timeout(ANSWER, observed.try_any(ready)).await??, "PostgreSQL ends the requests of a worker that left");
        Ok(blocker.rollback().await?)
    }
}

fn options(pool: &PgPool, attempts: u32, grace: &str) -> Value {
    let mut url = pool.connect_options().to_url_lossy();
    url.query_pairs_mut().append_pair("application_name", PROCESS);
    json!({ "protocol": protocol(), "source": { "url": url.as_str(), "name": QUEUE }, "worker": { "retry": { "attempts": attempts }, "grace_period": grace } })
}

async fn queued(case: &str, attempts: u32, grace: &str, run: impl AsyncFnOnce(&Job<'_>, Worker) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = &installed(&server, case, &[local(QUEUE)]).await?;
    let options = options(pool, attempts, grace);
    let job = Job::send(pool, &options, 17).await?;
    run(&job, job.worker(1).await?).await?;
    Ok(server.dropped(pool).await?)
}

async fn settlements(executor: impl PgExecutor<'_>) -> Result<BTreeSet<(String, String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT id::text, settled::text, coalesce(outcome::text, 'waiting') FROM jobs.job WHERE settled IS NOT NULL").fetch(executor).try_collect().await
}

fn decoded<'text, T: Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_replacement_worker_finds_an_accepted_charge_before_sending_again(
    #[values(ChargeStage::Reserved, ChargeStage::CancelledDuringLookup, ChargeStage::Accepted, ChargeStage::ReceiptSaved, ChargeStage::ResultSaved)] stage: ChargeStage,
) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (pool, supplier) = (installed(&server, "effects", &[local(QUEUE)]).await?, server.pool("supplier").await?);
    sqlx::raw_sql("CREATE TABLE charge (key uuid, receipt uuid DEFAULT uuidv7())").execute(&supplier).await?;
    let charge = async |key: Uuid| {
        let mut transaction = supplier.begin().await?;
        let receipt = sqlx::query_scalar::<_, Uuid>("INSERT INTO charge (key) VALUES ($1) RETURNING receipt").bind(key).fetch_one(&mut *transaction).await?;
        transaction.commit().await?;
        Ok::<_, sqlx::Error>(receipt)
    };
    let options = options(&pool, 2, "8s");
    let job = Job::send(&pool, &options, 17).await?;
    let mut first = job.worker(1).await?;
    let mut ask = json!({ "delivery": first.lease.delivery, "request": 1, "operation": { "kind": "step", "name": "charge" }, "external": true });
    let key = match first.ask(&ask).await? {
        Event::Recorded { effect: Some(Reservation { key, unknown: false, receipt: None }), result: None } => Ok(key),
        other => Err(format!("expected a new reservation, got {other:?}")),
    }?;
    let expected = match stage {
        ChargeStage::Reserved | ChargeStage::CancelledDuringLookup => Some((key, None)),
        ChargeStage::Accepted => {
            charge(key).await?;
            Some((key, None))
        }
        ChargeStage::ReceiptSaved => {
            let receipt = charge(key).await?;
            drop(ask.as_object_mut().ok_or("reservation call is not an object")?.insert("receipt".to_owned(), json!(receipt)));
            let reservation = Reservation { key, unknown: true, receipt: Some(receipt) };
            assert_eq!(first.ask(&ask).await?, Event::Recorded { effect: Some(reservation), result: None });
            Some((key, Some(receipt.to_string())))
        }
        ChargeStage::ResultSaved => {
            let receipt = charge(key).await?;
            drop(ask.as_object_mut().ok_or("reservation call is not an object")?.insert("result".to_owned(), json!(receipt)));
            assert_eq!(first.ask(&ask).await?, Event::Recorded { effect: None, result: Some(receipt) });
            first.decoded(1).await?;
            None
        }
    };
    first.child.kill().await?;
    let expired = sqlx::query("UPDATE jobs.job SET visible_at = jobs.now() WHERE delivery = $1::uuid").bind(&first.lease.delivery).execute(&pool).await?;
    assert_eq!(expired.rows_affected(), 1, "the killed worker left an active lease");
    let (observed, returned, stop) = (Cell::new(None), Cell::new(None), CancellationToken::new());
    let schema = Schema::default();
    let config = WorkerConfig { lease: const { PositiveDuration::new(Duration::from_secs(4)).unwrap() }, ..WorkerConfig::default() };
    let worker = zirbana_jobs::Postgres::new(pool.clone(), schema.clone()).queue(QUEUE.to_owned(), config);
    let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
        let lookup = async |reserved: Uuid, receipt: Option<&str>| {
            observed.set(Some((reserved, receipt.map(str::to_owned))));
            let saved = sqlx::query_scalar::<_, Uuid>("SELECT receipt FROM charge WHERE key = $1").bind(reserved).fetch_optional(&supplier).await?;
            if matches!(stage, ChargeStage::CancelledDuringLookup) {
                schema.cancel(&pool, QUEUE, delivery.envelope().lease.id).await?;
                delivery.cancelled().await;
            }
            Ok::<_, JobsError>(saved.map_or(EffectOutcome::Absent, |result| EffectOutcome::Applied { result, receipt: Some(result.to_string()) }))
        };
        let dispatch = async |reserved| Ok(EffectOutcome::Applied { result: charge(reserved).await?, receipt: None });
        returned.set(Some(delivery.step_external("charge", lookup, dispatch).await));
        stop.cancel();
        Outcome::Completed
    });
    timeout(ANSWER, run).await??;
    let charges = sqlx::query_as::<_, (Uuid, Uuid)>("SELECT key, receipt FROM charge").fetch_all(&supplier).await?;
    let result = returned.into_inner().ok_or("no replacement delivery")?;
    assert_eq!(observed.into_inner(), expected, "{stage:?}");
    let outcome = match stage {
        ChargeStage::CancelledDuringLookup => {
            assert!(matches!(result, Err(StepError::Worker(JobsError::LeaseLost { .. }))) && charges.is_empty(), "charge after cancellation: {charges:?}, {result:?}");
            "cancelled"
        }
        _ => {
            assert_eq!(charges, [(key, result?)], "{stage:?}");
            "done"
        }
    };
    assert_eq!(job.state().await?, (outcome.to_owned(), 2, None));
    server.dropped(&supplier).await?;
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::missing(|delivery: &str| vec![json!({ "check": { "delivery": delivery, "request": 2 } })])]
#[case::failed(|delivery: &str| vec![
    json!({ "ask": { "delivery": delivery, "request": 2, "operation": { "kind": "sleep", "name": "sleep" }, "delay": "1h" } }),
    json!({ "failed": { "delivery": delivery, "request": 1 } }),
])]
#[tokio::test]
async fn an_undecoded_replay_cannot_suspend_or_complete(#[case] calls: fn(&str) -> Vec<Value>) -> Result<(), Box<dyn Error>> {
    queued("failed-replay", 2, "8s", async |job, mut first| {
        let receipt = Uuid::new_v4();
        let operation = json!({ "kind": "step", "name": "charge" });
        let opening = |lease: &Lease| json!({ "delivery": lease.delivery, "request": 1, "operation": operation });
        let recorded = Event::Recorded { effect: None, result: Some(receipt) };
        assert_matches!(first.ask(&opening(&first.lease)).await?, Event::Recorded { result: None, .. });
        let save = json!({ "delivery": first.lease.delivery, "request": 1, "operation": operation, "result": receipt });
        assert_eq!(first.ask(&save).await?, recorded);
        first.decoded(1).await?;
        first.interrupt(Interruption::Disconnect).await?;
        assert_eq!(first.exit().await?, (vec![], ExitCode::Ok));

        let mut replay = job.worker(2).await?;
        assert_eq!(replay.ask(&opening(&replay.lease)).await?, recorded);
        let delivery = &replay.lease.delivery;
        for call in calls(delivery) {
            write(&mut replay.child, &call).await?;
        }
        assert_eq!(read(&mut replay.output).await?, Event::Refused { delivery: delivery.clone(), request: 2 });
        replay.complete().await?;
        replay.interrupt(Interruption::Request).await?;
        assert_eq!(replay.exit().await?, (vec![Event::Shutdown], ExitCode::Ok));
        assert_matches!(Schema::default().status(job.pool, QUEUE, job.id.parse()?).await?, Some(JobStatus::Failed { cause: DeadLetterCause::Attempts, .. }));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_completion_for_another_job_cannot_settle_the_delivery() -> Result<(), Box<dyn Error>> {
    queued("wrong-job", 1, "8s", async |job, mut worker| {
        let unrelated = json!({ "complete": { "id": Uuid::new_v4(), "delivery": worker.lease.delivery, "outcome": { "failed": {} } } });
        write(&mut worker.child, &unrelated).await?;
        worker.complete().await?;
        worker.interrupt(Interruption::Request).await?;
        assert_eq!(worker.exit().await?, (vec![Event::Shutdown], ExitCode::Ok));
        assert_matches!(Schema::default().status(job.pool, QUEUE, job.id.parse()?).await?, Some(JobStatus::Completed { .. }));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn parent_loss_exhausts_the_job_and_the_queue_advances() -> Result<(), Box<dyn Error>> {
    queued("parent-lost", 2, "8s", async |job, mut first| {
        first.interrupt(Interruption::Disconnect).await?;
        assert_eq!(first.exit().await?, (vec![], ExitCode::Ok), "disconnected on {:?}", first.lease);
        assert_eq!(job.state().await?, ("waiting".to_owned(), 1, None), "first disconnect spends one attempt");
        let mut second = job.worker(2).await?;
        second.interrupt(Interruption::Disconnect).await?;
        assert_eq!(second.exit().await?, (vec![], ExitCode::Ok), "disconnected on {:?}", second.lease);
        assert_ne!(first.lease.delivery, second.lease.delivery, "each attempt needs a fresh delivery");
        assert_eq!(job.state().await?, ("attempts".to_owned(), 2, None), "second disconnect exhausts both attempts");
        let letters = Schema::default().dead_letters(job.pool, QUEUE, NonZero::<u16>::MAX).await?;
        let observed = letters
            .iter()
            .map(|letter| Ok((letter.id.to_string(), letter.attempt.get(), letter.cause, &letter.headers, decoded(letter.payload.get())?)))
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        assert_eq!(observed, [(job.id.clone(), 2, DeadLetterCause::Attempts, &job.headers, job.payload.clone())], "only the exhausted job is dead");
        let done = Job::send(job.pool, job.options, 29).await?.finish(1).await?;
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([second.lease.receipt("attempts"), done.receipt("done")]), "each job keeps the delivery that ended it");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn shutdown_returns_the_last_attempt(#[values(Interruption::Request, Interruption::Terminate)] interruption: Interruption) -> Result<(), Box<dyn Error>> {
    queued("release", 1, "1s", async |job, mut worker| {
        worker.interrupt(interruption).await?;
        let cancel = Event::Cancel { lease: worker.lease.clone(), reason: "shutdown".to_owned() };
        assert_eq!(worker.exit().await?, (vec![cancel, Event::Shutdown], ExitCode::Ok), "{interruption:?} cancels the held work before shutdown");
        assert_eq!(job.state().await?, ("waiting".to_owned(), 0, None), "{interruption:?} frees the sole attempt");
        let done = job.finish(1).await?;
        assert_ne!(worker.lease.delivery, done.delivery, "a released token cannot be reused");
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([done.receipt("done")]), "only the replacement completes the job");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn finishing_during_grace_stops_before_the_next_job() -> Result<(), Box<dyn Error>> {
    queued("grace", 1, "10m", async |job, mut worker| {
        let (schema, id) = (Schema::default(), job.id.parse::<Uuid>()?);
        let reported = async |handling: &[Uuid], settling: &[Uuid]| {
            let snapshots = stream::repeat(()).then(|()| schema.statistics_for(job.pool, QUEUE));
            let observed = snapshots.try_any(|report| {
                ready(matches!(report.draining_workers.as_slice(), [drain] if
                    drain.queue == QUEUE && drain.handling == handling && drain.settling == settling &&
                    drain.handling_remaining.is_positive() && drain.shutdown_remaining > drain.handling_remaining
                ))
            });
            Ok::<_, Box<dyn Error>>(timeout(ANSWER, observed).await??)
        };
        let next = Job::send(job.pool, job.options, 29).await?;
        worker.interrupt(Interruption::Request).await?;
        assert!(reported(&[id], &[]).await?);
        let blocker = job.block(&mut worker).await?;
        assert!(reported(&[], &[id]).await?);
        blocker.rollback().await?;
        assert_eq!(worker.exit().await?, (vec![Event::Shutdown], ExitCode::Ok), "completion ends a ten minute grace early");
        assert!(schema.statistics_for(job.pool, QUEUE).await?.draining_workers.is_empty(), "the settled worker left the queue");
        assert_eq!(job.state().await?, ("done".to_owned(), 1, None), "work returned during grace completes");
        assert_eq!(next.state().await?, ("waiting".to_owned(), 0, None), "shutdown leaves queued work untouched");
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([worker.lease.receipt("done")]), "only the original delivery settles");
        Ok(())
    })
    .await
}

#[rstest]
#[case::request(Interruption::Request, vec![Event::Shutdown])]
#[case::sigterm(Interruption::Terminate, vec![Event::Shutdown])]
#[case::parent_lost(Interruption::Disconnect, Vec::new())]
#[tokio::test]
async fn unblocking_during_grace_commits_once(#[case] interruption: Interruption, #[case] announced: Vec<Event>) -> Result<(), Box<dyn Error>> {
    queued("unblock", 2, "20s", async |job, mut worker| {
        let blocker = job.block(&mut worker).await?;
        worker.interrupt(interruption).await?;
        assert_eq!(job.state().await?, ("waiting".to_owned(), 1, Some(worker.lease.delivery.clone())), "blocked work retains its lease");
        blocker.rollback().await?;
        assert_eq!(worker.exit().await?, (announced, ExitCode::Ok), "{interruption:?} after settlement began");
        assert_eq!(job.state().await?, ("done".to_owned(), 1, None), "{interruption:?} waits for the result");
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([worker.lease.receipt("done")]), "the original delivery settles once");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unconfirmed_job_without_a_receipt_can_retry() -> Result<(), Box<dyn Error>> {
    queued("cutoff", 2, "8s", async |job, mut worker| {
        let mut blocker = job.block(&mut worker).await?;
        worker.interrupt(Interruption::Terminate).await?;
        let exit = worker.exit().await?;
        let expired = "SELECT visible_at <= clock_timestamp() FROM jobs.job WHERE id = $1::uuid AND delivery = $2::uuid";
        assert!(sqlx::query_scalar::<_, bool>(expired).bind(&job.id).bind(&worker.lease.delivery).fetch_one(&mut *blocker).await?, "SIGTERM abandoned a live settlement");
        assert_eq!(settlements(&mut *blocker).await?, BTreeSet::new(), "no receipt while blocked through exit");
        job.unblock(blocker).await?;
        job.recover(&worker.lease).await?;
        assert_eq!(exit, (vec![Event::Shutdown], ExitCode::Unavailable), "SIGTERM while PostgreSQL could not confirm {:?}", worker.lease);
        Ok(())
    })
    .await
}
