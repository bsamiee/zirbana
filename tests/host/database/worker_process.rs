use core::assert_matches;
use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::process::{ExitStatus, Stdio};

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetter, DeadLetterCause, NewJob, WorkerConfig};
use zirbana_jobs_tests::decoded;

use super::worker::{Failed, PASSWORD, on, stored};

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

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Work {
    #[serde(flatten)]
    lease: Lease,
    headers: BTreeMap<String, String>,
    payload: Value,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Cancel {
    #[serde(flatten)]
    lease: Lease,
    reason: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Event {
    Work(Work),
    Cancel(Cancel),
    Shutdown,
}

#[derive(Debug, Clone, Copy)]
enum Interruption {
    Disconnect,
    Request { grace: &'static str },
    Terminate,
}

#[derive(Debug)]
struct Ended {
    events: Vec<Event>,
    status: Option<ExitStatus>,
}

struct WorkerProcess {
    child: Child,
    input: Option<ChildStdin>,
    output: Lines<BufReader<ChildStdout>>,
}

impl WorkerProcess {
    async fn start(url: &str, attempts: u32) -> Result<Self, Failed> {
        let mut child =
            Command::new(env!("CARGO_BIN_EXE_zirbana")).args(["internal", "work"]).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
        let input = child.stdin.take();
        let output = child.stdout.take().ok_or_else(|| io::Error::other("the worker opened no stdout"))?;
        let mut process = Self { child, input, output: BufReader::new(output).lines() };
        process.write(&json!({ "source": { "queue": { "store": "postgres", "url": url, "name": QUEUE } }, "retry": { "attempts": attempts } })).await?;
        Ok(process)
    }

    async fn write(&mut self, message: &Value) -> io::Result<()> {
        let input = self.input.as_mut().ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        input.write_all(format!("{message}\n").as_bytes()).await
    }

    async fn work(&mut self) -> Result<Work, Failed> {
        let line = timeout(ANSWER, self.output.next_line()).await??.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        match decoded(&line)? {
            Event::Work(work) => Ok(work),
            other @ (Event::Cancel(_) | Event::Shutdown) => Err(io::Error::other(format!("expected work, received {other:?}")).into()),
        }
    }

    async fn complete(&mut self, Lease { id, delivery, .. }: &Lease) -> io::Result<()> { self.write(&json!({ "complete": { "id": id, "delivery": delivery, "outcome": "completed" } })).await }

    async fn interrupt(&mut self, interruption: Interruption) -> io::Result<()> {
        match interruption {
            Interruption::Disconnect => {
                self.input = None;
                Ok(())
            }
            Interruption::Request { grace } => self.write(&json!({ "shutdown": { "grace_period": grace } })).await,
            Interruption::Terminate => {
                let process = self.child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or_else(|| io::Error::other("the worker already exited"))?;
                Ok(kill_process(process, Signal::TERM)?)
            }
        }
    }

    async fn ended(mut self, within: Duration) -> Result<Ended, Failed> {
        let mut events = Vec::new();
        let exiting = async {
            while let Some(line) = self.output.next_line().await? {
                events.push(decoded(&line)?);
            }
            Ok::<_, Failed>(self.child.wait().await?)
        };
        let status = match timeout(within, exiting).await {
            Ok(exited) => Some(exited?),
            Err(Elapsed { .. }) => {
                self.child.kill().await?;
                None
            }
        };
        Ok(Ended { events, status })
    }

    async fn finishes(mut self, lease: &Lease) -> Result<(), Failed> {
        self.complete(lease).await?;
        self.interrupt(Interruption::Request { grace: "20s" }).await?;
        let Ended { events, status } = self.ended(ANSWER).await?;
        assert_eq!((events, status.and_then(|status| status.code())), (vec![Event::Shutdown], Some(0)), "the worker settles {lease:?} and stops");
        Ok(())
    }
}

async fn queued(case: &str, run: impl AsyncFnOnce(&PgPool, &str) -> Result<(), Failed>) -> Result<(), Failed> {
    Box::pin(on(case, async |server| {
        stored(server, case, async |pool| {
            let options = pool.connect_options();
            let database = options.get_database().ok_or_else(|| io::Error::other("the pool names no database"))?;
            run(pool, &format!("postgres://postgres:{PASSWORD}@127.0.0.1:{}/{database}?sslmode=disable&application_name={PROCESS}", server.port)).await
        })
        .await
    }))
    .await
}

async fn sent(pool: &PgPool, payload: &Value) -> Result<String, Failed> { Ok(Schema::default().send(pool, QUEUE, &NewJob::new(payload)?.with_header("tenant".to_owned(), "acme".to_owned())).await?) }

async fn job(pool: &PgPool, id: &str) -> Result<(String, i32, Option<String>), sqlx::Error> {
    sqlx::query_as("SELECT state::text, attempt, delivery::text FROM jobs.job WHERE id = $1::uuid").bind(id).fetch_one(pool).await
}

async fn settlements(executor: impl PgExecutor<'_>) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT job::text, delivery::text, disposition FROM jobs.attempt_result ORDER BY recorded_at").fetch_all(executor).await
}

async fn block_settlements(connection: &mut PgConnection) -> Result<i32, sqlx::Error> {
    sqlx::query("LOCK TABLE jobs.attempt_result IN ACCESS EXCLUSIVE MODE").execute(&mut *connection).await?;
    sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(connection).await
}

async fn settling_waits_on(pool: &PgPool, holder: i32) -> Result<(), Failed> {
    const WAITING: &str = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE application_name = $1 AND $2 = ANY (pg_blocking_pids(pid)))";
    let waiting = stream::repeat(()).then(|()| sqlx::query_scalar::<_, bool>(WAITING).bind(PROCESS).bind(holder).fetch_one(pool));
    timeout(ANSWER, waiting.try_any(ready)).await??;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[tokio::test]
async fn a_parent_lost_during_each_attempt_spends_the_retry_budget_and_frees_the_queue() -> Result<(), Failed> {
    queued("parent-lost", async |pool, url| {
        let poison = sent(pool, &json!({ "n": 17 })).await?;
        let lost = async || {
            let mut process = WorkerProcess::start(url, 2).await?;
            let work = process.work().await?;
            process.interrupt(Interruption::Disconnect).await?;
            let Ended { events, status } = process.ended(ANSWER).await?;
            assert_eq!((events, status.is_some()), (Vec::new(), true), "a worker with no parent settles {work:?} and exits");
            Ok::<_, Failed>((work, job(pool, &poison).await?))
        };
        let (first, retried) = lost().await?;
        let (second, buried) = lost().await?;
        let delivered = |delivery: &Work, attempt| Work {
            lease: Lease { id: poison.clone(), delivery: delivery.lease.delivery.clone(), attempt },
            headers: BTreeMap::from([("tenant".to_owned(), "acme".to_owned())]),
            payload: json!({ "n": 17 }),
        };
        assert_eq!([&first, &second], [&delivered(&first, 1), &delivered(&second, 2)], "each parent receives the same job as its next attempt");
        assert_ne!(first.lease.delivery, second.lease.delivery, "each attempt holds a delivery of its own");
        assert_eq!([retried, buried], [("waiting".to_owned(), 1, None), ("dead".to_owned(), 2, None)], "each exit leaves its attempt settled");
        let letters = Schema::default().dead_letters(pool, QUEUE, NonZero::<u16>::MAX).await?;
        let letters = letters.into_iter().map(|DeadLetter { id, attempt, cause, headers, payload, .. }| (id, attempt.get(), cause, headers, payload.get().to_owned())).collect::<Vec<_>>();
        assert_eq!(letters, [(poison, 2, DeadLetterCause::Attempts, first.headers, first.payload.to_string())], "the exhausted job is one dead letter");
        let healthy = sent(pool, &json!({ "n": 29 })).await?;
        let mut process = WorkerProcess::start(url, 2).await?;
        let next = process.work().await?;
        assert_eq!((&next.lease.id, next.lease.attempt), (&healthy, 1), "the queue moves on to the job behind the dead one");
        process.finishes(&next.lease).await?;
        assert_eq!(job(pool, &healthy).await?, ("done".to_owned(), 1, None));
        Ok(())
    })
    .await
}

#[rstest]
#[case::request("release-request", Interruption::Request { grace: "1s" })]
#[case::sigterm_with_the_default_grace("release-sigterm", Interruption::Terminate)]
#[tokio::test]
async fn a_shutdown_past_its_grace_returns_the_attempt_of_unfinished_work(#[case] name: &str, #[case] interruption: Interruption) -> Result<(), Failed> {
    queued(name, async |pool, url| {
        let id = sent(pool, &json!({ "n": 17 })).await?;
        let mut process = WorkerProcess::start(url, 1).await?;
        let held = process.work().await?.lease;
        process.interrupt(interruption).await?;
        let Ended { events, status } = process.ended(ANSWER).await?;
        let cancelled = Event::Cancel(Cancel { lease: held.clone(), reason: "shutdown".to_owned() });
        assert_eq!((events, status.and_then(|status| status.code())), (vec![cancelled, Event::Shutdown], Some(0)), "{interruption:?} cancels the held work, then stops");
        assert_eq!(job(pool, &id).await?, ("waiting".to_owned(), 0, None), "the sole attempt is available again");
        let mut successor = WorkerProcess::start(url, 1).await?;
        let again = successor.work().await?.lease;
        assert_eq!((&again.id, again.attempt), (&id, 1), "the next worker gets the whole budget");
        assert_ne!(again.delivery, held.delivery, "the released delivery is spent");
        successor.finishes(&again).await?;
        assert_eq!(settlements(pool).await?, [(id.clone(), held.delivery, "release".to_owned()), (id, again.delivery, "done".to_owned())]);
        Ok(())
    })
    .await
}

// --- [SETTLEMENT]

#[tokio::test]
async fn work_finished_during_grace_settles_once_and_ends_the_shutdown_early() -> Result<(), Failed> {
    queued("grace", async |pool, url| {
        let id = sent(pool, &json!({ "n": 17 })).await?;
        let mut process = WorkerProcess::start(url, 1).await?;
        let held = process.work().await?.lease;
        process.interrupt(Interruption::Request { grace: "10m" }).await?;
        process.complete(&held).await?;
        let Ended { events, status } = process.ended(ANSWER).await?;
        assert_eq!((events, status.and_then(|status| status.code())), (vec![Event::Shutdown], Some(0)), "the settlement ends a ten minute grace");
        assert_eq!(job(pool, &id).await?, ("done".to_owned(), 1, None));
        assert_eq!(settlements(pool).await?, [(id, held.delivery, "done".to_owned())], "the original delivery settles once");
        Ok(())
    })
    .await
}

#[rstest]
#[case::shutdown("settle-shutdown", Interruption::Request { grace: "20s" }, vec![Event::Shutdown])]
#[case::parent_lost("settle-lost", Interruption::Disconnect, Vec::new())]
#[tokio::test]
async fn a_settlement_unblocked_during_grace_commits_once(#[case] name: &str, #[case] interruption: Interruption, #[case] announced: Vec<Event>) -> Result<(), Failed> {
    queued(name, async |pool, url| {
        let id = sent(pool, &json!({ "n": 17 })).await?;
        let mut process = WorkerProcess::start(url, 2).await?;
        let held = process.work().await?.lease;
        let mut blocker = pool.begin().await?;
        let holder = block_settlements(&mut blocker).await?;
        process.complete(&held).await?;
        settling_waits_on(pool, holder).await?;
        process.interrupt(interruption).await?;
        settling_waits_on(pool, holder).await?;
        assert_eq!(job(pool, &id).await?, ("waiting".to_owned(), 1, Some(held.delivery.clone())), "the blocked settlement has changed nothing");
        blocker.rollback().await?;
        let Ended { events, status } = process.ended(ANSWER).await?;
        assert_eq!((events, status.and_then(|status| status.code())), (announced, Some(0)), "{interruption:?} waits for the settlement");
        assert_eq!(job(pool, &id).await?, ("done".to_owned(), 1, None));
        assert_eq!(settlements(pool).await?, [(id, held.delivery, "done".to_owned())], "the original delivery settles once");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_settlement_blocked_past_the_cutoff_fails_the_worker_and_leaves_its_job_recoverable() -> Result<(), Failed> {
    queued("cutoff", async |pool, url| {
        let id = sent(pool, &json!({ "n": 17 })).await?;
        let mut process = WorkerProcess::start(url, 2).await?;
        let held = process.work().await?.lease;
        let mut blocker = pool.begin().await?;
        let holder = block_settlements(&mut blocker).await?;
        process.complete(&held).await?;
        settling_waits_on(pool, holder).await?;
        process.interrupt(Interruption::Request { grace: "1s" }).await?;
        let Ended { events, status } = process.ended(WorkerConfig::default().lease.get() + Duration::from_secs(10)).await?;
        assert_eq!((events, status.is_some()), (vec![Event::Shutdown], true), "the worker announces shutdown and exits while its settlement is blocked");
        assert_eq!(settlements(&mut *blocker).await?, [], "nothing settled before the exit");
        blocker.rollback().await?;
        let mut successor = WorkerProcess::start(url, 2).await?;
        let again = successor.work().await?.lease;
        assert_eq!((&again.id, again.attempt), (&id, 2), "the unsettled job is delivered again");
        assert_ne!(again.delivery, held.delivery, "the lost delivery stays spent");
        successor.finishes(&again).await?;
        assert_eq!(settlements(pool).await?, [(id, again.delivery, "done".to_owned())], "only the second delivery settles");
        assert_matches!(status.and_then(|status| status.code()), Some(1..), "a worker that lost the settlement of finished work reports a failure");
        Ok(())
    })
    .await
}
