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
use zirbana_jobs::bindings::protocol;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetterCause, NewJob, WorkerConfig};

use super::worker::{Failed, on, stored};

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
    Shutdown,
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

impl Worker {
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

    async fn exit(&mut self) -> Result<(Vec<Event>, ExitCode), Failed> {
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
    async fn send(pool: &'pool PgPool, options: &'pool Value, number: u32) -> Result<Self, Failed> {
        let payload = json!({ "n": number });
        let message = NewJob::new(&payload)?.with_header("tenant".to_owned(), "acme".to_owned());
        Ok(Self { pool, options, id: Schema::default().send(pool, QUEUE, &message).await?.to_string(), headers: message.headers, payload })
    }

    async fn state(&self) -> Result<(String, i32, Option<String>), sqlx::Error> {
        sqlx::query_as("SELECT coalesce(outcome::text, 'waiting'), attempt, delivery::text FROM jobs.job WHERE id = $1::uuid").bind(&self.id).fetch_one(self.pool).await
    }

    async fn worker(&self, attempt: i32) -> Result<Worker, Failed> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(["internal", "work"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        let mut output = BufReader::new(child.stdout.take().ok_or_else(|| io::Error::other("worker has no stdout"))?);
        write(&mut child, self.options).await?;
        let mut line = String::new();
        timeout(ANSWER, output.read_line(&mut line)).await??;
        let event = decoded::<Event>(&line)?;
        let (state, count, delivery) = self.state().await?;
        assert_eq!((state.as_str(), count), ("waiting", attempt), "PostgreSQL lease for {event:?}");
        let lease = Lease { id: self.id.clone(), delivery: delivery.ok_or_else(|| io::Error::other(format!("no delivery for {event:?}")))?, attempt };
        assert_eq!(event, Event::Work { lease: lease.clone(), headers: self.headers.clone(), payload: self.payload.clone() }, "work for the published job");
        Ok(Worker { child, output, lease })
    }

    async fn finish(&self, attempt: i32) -> Result<Lease, Failed> {
        let mut worker = self.worker(attempt).await?;
        worker.complete().await?;
        worker.interrupt(Interruption::Request).await?;
        assert_eq!(worker.exit().await?, (vec![Event::Shutdown], ExitCode::Ok), "finishing {:?}", worker.lease);
        assert_eq!(self.state().await?, ("done".to_owned(), attempt, None), "completed {:?}", worker.lease);
        Ok(worker.lease)
    }

    async fn recover(&self, lost: &Lease) -> Result<(), Failed> {
        let recovered = self.finish(lost.attempt + 1).await?;
        assert_ne!(lost.delivery, recovered.delivery, "a new attempt needs a fresh token");
        assert_eq!(settlements(self.pool).await?, BTreeSet::from([recovered.receipt("done")]), "only the replacement settles");
        Ok(())
    }

    async fn block(&self, worker: &mut Worker) -> Result<Transaction<'static, Postgres>, Failed> {
        const WAITING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE application_name = $1 AND $2 = ANY (pg_blocking_pids(pid)))";
        let mut blocker = self.pool.begin().await?;
        sqlx::query("LOCK TABLE jobs.job IN SHARE MODE").execute(&mut *blocker).await?;
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *blocker).await?;
        worker.complete().await?;
        let observed = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(WAITING).bind(PROCESS).bind(holder).fetch_one(self.pool));
        assert!(timeout(ANSWER, observed.try_any(ready)).await??, "PostgreSQL must block the settlement of {:?}", worker.lease);
        Ok(blocker)
    }

    async fn unblock(&self, blocker: Transaction<'_, Postgres>) -> Result<(), Failed> {
        const LEFT: &str = "SELECT NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1)";
        let observed = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(LEFT).bind(PROCESS).fetch_one(self.pool));
        assert!(timeout(ANSWER, observed.try_any(ready)).await??, "PostgreSQL ends the requests of a worker that left");
        Ok(blocker.rollback().await?)
    }
}

async fn queued(case: &str, attempts: u32, grace: &str, run: impl AsyncFnOnce(&Job<'_>, Worker) -> Result<(), Failed>) -> Result<(), Failed> {
    Box::pin(on(case, async |server| {
        stored(server, case, async |pool| {
            let mut url = pool.connect_options().to_url_lossy();
            url.query_pairs_mut().append_pair("application_name", PROCESS);
            let options = json!({ "protocol": protocol(), "source": { "url": url.as_str(), "name": QUEUE }, "worker": { "retry": { "attempts": attempts }, "grace_period": grace } });
            let job = Job::send(pool, &options, 17).await?;
            run(&job, job.worker(1).await?).await
        })
        .await
    }))
    .await
}

async fn settlements(executor: impl PgExecutor<'_>) -> Result<BTreeSet<(String, String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT id::text, settled::text, coalesce(outcome::text, 'waiting') FROM jobs.job WHERE settled IS NOT NULL").fetch(executor).try_collect().await
}

fn decoded<'text, T: Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn parent_loss_exhausts_the_job_and_the_queue_advances() -> Result<(), Failed> {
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
        let observed =
            letters.iter().map(|letter| Ok((letter.id.to_string(), letter.attempt.get(), letter.cause, &letter.headers, decoded(letter.payload.get())?))).collect::<Result<Vec<_>, Failed>>()?;
        assert_eq!(observed, [(job.id.clone(), 2, DeadLetterCause::Attempts, &job.headers, job.payload.clone())], "only the exhausted job is dead");
        let done = Job::send(job.pool, job.options, 29).await?.finish(1).await?;
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([second.lease.receipt("attempts"), done.receipt("done")]), "each job keeps the delivery that ended it");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test]
async fn shutdown_returns_the_last_attempt(#[values(Interruption::Request, Interruption::Terminate)] interruption: Interruption) -> Result<(), Failed> {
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
async fn finishing_during_grace_stops_before_the_next_job() -> Result<(), Failed> {
    queued("grace", 1, "10m", async |job, mut worker| {
        let next = Job::send(job.pool, job.options, 29).await?;
        worker.interrupt(Interruption::Request).await?;
        worker.complete().await?;
        assert_eq!(worker.exit().await?, (vec![Event::Shutdown], ExitCode::Ok), "completion ends a ten minute grace early");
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
async fn unblocking_during_grace_commits_once(#[case] interruption: Interruption, #[case] announced: Vec<Event>) -> Result<(), Failed> {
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
async fn a_settlement_after_a_takeover_changes_nothing() -> Result<(), Failed> {
    queued("expired", 2, "1s", async |job, mut worker| {
        let mut blocker = job.block(&mut worker).await?;
        worker.interrupt(Interruption::Request).await?;
        let expire = "UPDATE jobs.job SET visible_at = clock_timestamp(), delivery = uuidv7() WHERE id = $1::uuid AND delivery = $2::uuid";
        assert_eq!(sqlx::query(expire).bind(&job.id).bind(&worker.lease.delivery).execute(&mut *blocker).await?.rows_affected(), 1, "give the blocked job to another delivery");
        blocker.commit().await?;
        let exit = worker.exit().await?;
        job.recover(&worker.lease).await?;
        assert_eq!(exit, (vec![Event::Shutdown], ExitCode::Ok), "the replaced delivery leaves the job to its successor");
        Ok(())
    })
    .await
}

#[rstest]
#[case::sigterm(Interruption::Terminate, vec![Event::Shutdown])]
#[case::parent_lost(Interruption::Disconnect, Vec::new())]
#[tokio::test]
async fn an_unconfirmed_job_without_a_receipt_can_retry(#[case] interruption: Interruption, #[case] announced: Vec<Event>) -> Result<(), Failed> {
    queued("cutoff", 2, "8s", async |job, mut worker| {
        let mut blocker = job.block(&mut worker).await?;
        worker.interrupt(interruption).await?;
        let exit = worker.exit().await?;
        let expired = "SELECT visible_at <= clock_timestamp() FROM jobs.job WHERE id = $1::uuid AND delivery = $2::uuid";
        assert!(sqlx::query_scalar::<_, bool>(expired).bind(&job.id).bind(&worker.lease.delivery).fetch_one(&mut *blocker).await?, "{interruption:?} abandoned a live settlement");
        assert_eq!(settlements(&mut *blocker).await?, BTreeSet::new(), "no receipt while blocked through exit");
        job.unblock(blocker).await?;
        job.recover(&worker.lease).await?;
        assert_eq!(exit, (announced, ExitCode::Unavailable), "{interruption:?} while PostgreSQL could not confirm {:?}", worker.lease);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unconfirmed_replay_keeps_the_earlier_receipt() -> Result<(), Failed> {
    queued("committed", 2, "1s", async |job, mut worker| {
        let committed = sqlx::query_scalar::<_, bool>("SELECT jobs.complete($1::uuid, $2::uuid)").bind(&job.id).bind(&worker.lease.delivery).fetch_one(job.pool).await?;
        assert!(committed, "a separate connection commits the delivery first");
        let mut blocker = job.block(&mut worker).await?;
        worker.interrupt(Interruption::Request).await?;
        let exit = worker.exit().await?;
        assert_eq!(settlements(&mut *blocker).await?, BTreeSet::from([worker.lease.receipt("done")]), "the earlier receipt stands while its replay is blocked");
        job.unblock(blocker).await?;
        let done = Job::send(job.pool, job.options, 29).await?.finish(1).await?;
        assert_eq!(job.state().await?, ("done".to_owned(), 1, None), "the committed job never reopens");
        assert_eq!(settlements(job.pool).await?, BTreeSet::from([worker.lease.receipt("done"), done.receipt("done")]), "the next worker receives only fresh work");
        assert_eq!(exit, (vec![Event::Shutdown], ExitCode::Unavailable), "the worker never confirmed its replay");
        Ok(())
    })
    .await
}
