use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::{pending, ready};
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io;

use futures::{StreamExt, TryFutureExt, stream};
use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{pause, resume, sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{
    DeadLetterCause, DeadLetterFilter, ErrorCode, IntoOutcome, JobStatus, JobsError, NewJob, Outcome, Pause, PositiveDuration, Postgres, Replay, RetryPolicy, Settlement, SignalResult, StepError,
    Steps, Worker, WorkerConfig,
};
use zirbana_jobs_tests::postgres::{installed, local};
use zirbana_jobs_tests::schedules::replicas_send_missed_times_once;
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{SharedServer, unique, until};

use super::queue::Held;

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";

fn seconds(count: u64) -> PositiveDuration { PositiveDuration::new(Duration::from_secs(count)).unwrap_or(PositiveDuration::MAX) }

fn impatient() -> WorkerConfig {
    let moment = const { PositiveDuration::new(Duration::from_millis(20)).unwrap() };
    WorkerConfig { lease: seconds(1), poll_interval: moment, retry: RetryPolicy { attempts: NonZero::<u32>::MAX, initial: moment, cap: moment, ..RetryPolicy::default() }, ..WorkerConfig::default() }
}

fn reached(pool: &PgPool, port: u16) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()).port(port) }

async fn charged(worker: Worker, observer: &PgPool, queue: &str) -> Result<(), Box<dyn Error>> {
    let finished = until(observer, format!("NOT EXISTS (SELECT FROM jobs.job WHERE queue = '{queue}' AND finished_at IS NULL)"));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let misreported = RefCell::new(Vec::new());
    let run = worker.run(const { NonZero::new(3).unwrap() }, async { drop(stopped.await) }, async |mut delivery| {
        let first = delivery.envelope().lease.attempt.get() == 1;
        let kind = delivery.envelope().decode::<String>().unwrap_or_default();
        let reserved = delivery.step_in_transaction("reserve", async |_, connection| {
            sqlx::query_scalar::<_, i64>("INSERT INTO reserved (queue, kind) VALUES ($1, $2) RETURNING id").bind(queue).bind(&kind).fetch_one(connection).await
        });
        let Ok(receipt) = reserved.await else { return Outcome::Retry { delay: None, reason: None } };
        let post = async |connection: &mut PgConnection| {
            sqlx::query("INSERT INTO charged (queue, kind, receipt) VALUES ($1, $2, $3)").bind(queue).bind(&kind).bind(receipt).execute(&mut *connection).await?;
            match kind.as_str() {
                "fails" if first => Err(sqlx::Error::RowNotFound),
                "outlasts its lease" => sqlx::query("SELECT pg_sleep(3)").execute(connection).await.map(drop),
                _ => Ok(()),
            }
        };
        let Err(failure) = delivery.complete_in_transaction(post).await else { return Outcome::Completed };
        let committed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM charged WHERE receipt = $1)").bind(receipt).fetch_one(observer).await;
        if !matches!(committed, Ok(false)) {
            misreported.borrow_mut().push(failure.to_string());
        }
        match failure {
            StepError::Handler(sqlx::Error::RowNotFound) => Outcome::Completed,
            _ => Outcome::Retry { delay: None, reason: None },
        }
    });
    let ending = async {
        let outcome = finished.await;
        drop(stop);
        outcome
    };
    let (ran, settled) = tokio::join!(run, ending);
    settled?;
    ran?;
    assert!(misreported.borrow().is_empty(), "incorrect charge outcomes: {misreported:?}");
    Ok(())
}

async fn ledger(pool: &PgPool, queue: &str) -> Result<Vec<(String, i64, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT r.kind, count(DISTINCT r.id), count(c.receipt) FROM reserved r LEFT JOIN charged c ON c.receipt = r.id AND c.kind = r.kind WHERE r.queue = $1 GROUP BY r.kind ORDER BY r.kind",
    )
    .bind(queue)
    .fetch_all(pool)
    .await
}

const LEDGER: &str = "CREATE TABLE reserved (id bigint GENERATED ALWAYS AS IDENTITY, queue text, kind text); CREATE TABLE charged (queue text, kind text, receipt bigint)";

async fn through_proxy(port: NonZero<u16>, receive: impl AsyncFnOnce(u16, watch::Sender<()>) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let silent = watch::Sender::<()>::default();
    let entrance = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let through = entrance.local_addr()?.port();
    let upstream = (Ipv4Addr::LOCALHOST, port.get());
    let arrivals = stream::try_unfold(entrance, async |listener: TcpListener| Ok::<_, io::Error>(Some((listener.accept().await?.0, listener))));
    let forward = async |client: io::Result<TcpStream>| {
        let mut client = client?;
        let mut lost = silent.subscribe();
        let mut database = TcpStream::connect(upstream).await?;
        tokio::select! {
            biased;
            _ = lost.changed() => pending().await,
            _ = copy_bidirectional(&mut client, &mut database) => Ok::<(), io::Error>(()),
        }
    };
    let failures = RefCell::new(Vec::new());
    let forwarding = arrivals.for_each_concurrent(None, |client| forward(client).unwrap_or_else(|error| failures.borrow_mut().push(error)));
    let result = tokio::select! {
        () = forwarding => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
        received = receive(through, silent.clone()) => received,
    };
    assert!(failures.borrow().is_empty(), "database proxy failed with {failures:?} while the worker returned {result:?}");
    result
}

async fn closed(worker: Worker) -> Result<(), Box<dyn Error>> {
    Ok(timeout(Duration::from_secs(60), worker.close()).await.map_err(|_elapsed| "the worker went on closing for longer than its grace period and its lease")??)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSACTIONS]

#[rstest]
#[tokio::test]
async fn a_handlers_rows_and_its_completion_commit_once_whichever_answer_is_lost(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "charges", &[]).await?;
    sqlx::raw_sql(LEDGER).execute(&pool).await?;
    let upstream = format!("127.0.0.1:{}", server.port);
    let swept = sweep(fault, 12, async |point| {
        let queue = unique(ORDERS);
        Schema::default().define(&pool, &local(&queue)).await?;
        let id = Schema::default().queue(&queue).typed().send(&pool, &NewJob::new(&"plain")?).await?;
        let (port, _proxy) = wire::postgres(upstream.clone(), point).await?;
        let open = |options| PgPoolOptions::new().max_connections(2).connect_lazy_with(options);
        let first = Postgres::new(open(reached(&pool, port)), Schema::default()).queue(queue.clone(), impatient());
        let ended = point.run(charged(first, &pool, &queue)).await.transpose()?;
        if ended.is_none() {
            charged(Postgres::new(open(reached(&pool, server.port.get())), Schema::default()).queue(queue.clone(), impatient()), &pool, &queue).await?;
        }
        assert_eq!(ledger(&pool, &queue).await?, [("plain".to_owned(), 1, 1)], "one reservation and its charge, {point}");
        let status = Schema::default().queue(&queue).status(&pool, id).await?;
        assert!(matches!(status, Some(JobStatus::Completed { .. })), "{status:?}, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_commit_that_nobody_can_confirm_is_reported_as_unknown_though_it_stands() -> Result<(), Box<dyn Error>> {
    const HELD_AT_COMMIT: &str = "CREATE TABLE charge (id int);
        CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock(1); RETURN NULL; END $$;
        CREATE CONSTRAINT TRIGGER held AFTER INSERT ON charge DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION hold()";
    const COMMITTING: &str = "EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database WHERE d.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted)";
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "unconfirmed", &[local(ORDERS)]).await?;
    sqlx::raw_sql(HELD_AT_COMMIT).execute(&pool).await?;
    Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), &Failpoint::off()).await?;
    let through = PgPoolOptions::new().max_connections(1).connect_lazy_with(reached(&pool, port));
    let worker = Postgres::new(through, Schema::default()).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(600), ..WorkerConfig::default() });
    let delivery = work(&worker).await?;
    let mut holding = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *holding).await?;
    let charging = delivery.complete_in_transaction(async |connection| sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await.map(drop));
    let losing = async {
        until(&pool, COMMITTING).await?;
        drop(proxy);
        holding.rollback().await?;
        until(&pool, "EXISTS (SELECT FROM charge)").await?;
        pause();
        Ok::<_, Box<dyn Error>>(())
    };
    let (charged, lost) = tokio::join!(charging, losing);
    lost?;
    resume();
    assert_matches!(charged, Err(StepError::Worker(JobsError::CommitUnknown { .. })));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn every_finished_job_has_its_rows_once_beside_failing_effects_and_rival_workers() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "rivals", &[local(ORDERS)]).await?;
    sqlx::raw_sql(LEDGER).execute(&pool).await?;
    let jobs = [("fails", 2), ("outlasts its lease", 1), ("plain", 1)];
    for (kind, _) in jobs {
        Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&kind)?).await?;
    }
    let worker = || Postgres::new(PgPoolOptions::new().max_connections(3).connect_lazy_with(reached(&pool, server.port.get())), Schema::default()).queue(ORDERS.to_owned(), impatient());
    let (one, two) = tokio::join!(charged(worker(), &pool, ORDERS), charged(worker(), &pool, ORDERS));
    one?;
    two?;
    assert_eq!(ledger(&pool, ORDERS).await?, jobs.map(|(kind, _)| (kind.to_owned(), 1, 1)), "reservations and charges of each job");
    let attempts = sqlx::query_as::<_, (String, i32)>("SELECT message #>> '{}', attempt FROM jobs.job ORDER BY 1").fetch_all(&pool).await?;
    assert_eq!(attempts, jobs.map(|(kind, count)| (kind.to_owned(), count)), "attempts of each job");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn replaying_a_parent_keeps_repeated_charges_apart_from_the_outer_charge() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "nested", &[local(ORDERS)]).await?;
    sqlx::raw_sql("CREATE TABLE charge (amount int)").execute(&pool).await?;
    let order = NewJob::new(&"split order")?.with_retained_key("order-7".to_owned(), PositiveDuration::week());
    let id = schema.queue(ORDERS).typed().send(&pool, &order).await?;
    let jobs = Postgres::new(pool.clone(), schema.clone());
    let process = async |outcome: Outcome| -> Result<_, Box<dyn Error>> {
        let (stop, seen) = (CancellationToken::new(), Cell::new(None));
        let worker = jobs.queue(ORDERS.to_owned(), WorkerConfig::default());
        let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |mut delivery| {
            let charge = async |steps: &mut Steps, amount: i32| {
                let post =
                    async |_: &mut Steps, connection: &mut PgConnection| sqlx::query_scalar::<_, i32>("INSERT INTO charge VALUES ($1) RETURNING amount").bind(amount).fetch_one(connection).await;
                steps.step_in_transaction("charge", post).await
            };
            let receipts = async {
                let mut split = async |amount| delivery.step("order", async |steps| charge(steps, amount).await).await;
                let [two, five] = [split(2).await?, split(5).await?];
                Ok::<_, Box<dyn Error>>([two, five, charge(&mut delivery, 11).await?])
            };
            seen.set(Some(receipts.await));
            stop.cancel();
            outcome.clone()
        });
        timeout(Duration::from_secs(30), run).await??;
        seen.into_inner().ok_or("worker stopped without handling the order")?
    };
    let reason = "delivery address missing";
    let first = process(Outcome::Failed { reason: Some(reason.to_owned()) }).await?;
    let failed = |key| schema.queue(ORDERS).dead_letters(&pool, DeadLetterFilter { key, limit: NonZero::<u16>::MIN, .. });
    assert_matches!(failed(Some("order-8".to_owned())).await?.as_slice(), []);
    let letters = failed(Some("order-7".to_owned())).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected the failed order, got {letters:?}"))?;
    assert_eq!((letter.id, letter.key.as_deref(), letter.cause, letter.failure.as_deref()), (id, Some("order-7"), DeadLetterCause::Failed, Some(reason)));
    assert_eq!(schema.queue(ORDERS).replay(&pool, letter.occurrence()).await?, Replay::Queued, "the job can reclaim its own retained key");
    let replay = process(Outcome::Completed).await?;
    let amounts = sqlx::query_scalar::<_, i32>("SELECT amount FROM charge ORDER BY amount").fetch_all(&pool).await?;
    assert_eq!([first, replay], [[2, 5, 11]; 2]);
    assert_eq!(amounts, first);
    assert_matches!(schema.queue(ORDERS).status(&pool, id).await?, Some(JobStatus::Completed { .. }));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn cancelling_a_blocked_completion_frees_the_only_connection_for_retry() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "interrupted", &[local(ORDERS)]).await?;
    sqlx::raw_sql("CREATE TABLE charge (attempt bigint); CREATE TABLE invoice (id int)").execute(&pool).await?;
    let id = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let mut blocker = pool.begin().await?;
    sqlx::query("LOCK TABLE invoice IN ACCESS EXCLUSIVE MODE").execute(&mut *blocker).await?;
    let single = PgPoolOptions::new().max_connections(1).connect_lazy_with(reached(&pool, server.port.get()));
    let worker = Postgres::new(single, schema.clone()).queue(ORDERS.to_owned(), impatient());
    let stop = CancellationToken::new();
    let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let charge = delivery.complete_in_transaction(async |connection| {
            sqlx::query("INSERT INTO charge VALUES ($1)").bind(i64::from(attempt)).execute(&mut *connection).await?;
            match attempt {
                1 => sqlx::query("SELECT FROM invoice").execute(connection).await.map(drop),
                _ => Ok(()),
            }
        });
        match attempt {
            1 => tokio::select! {
                early = charge => Outcome::Failed { reason: Some(format!("{early:?} while the invoice was locked")) },
                waiting = until(&pool, "EXISTS (SELECT FROM pg_locks WHERE relation = 'invoice'::regclass AND NOT granted)") =>
                    waiting.map_or_else(|error| Outcome::Failed { reason: Some(error.to_string()) }, |()| Outcome::Completed),
            },
            _ => {
                let settled = charge.await;
                stop.cancel();
                settled.into_outcome()
            }
        }
    });
    timeout(Duration::from_secs(10), run).await??;
    blocker.rollback().await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT attempt FROM charge").fetch_all(&pool).await?, [2]);
    assert_matches!(schema.queue(ORDERS).status(&pool, id).await?, Some(JobStatus::Completed { .. }));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_handler_whose_job_was_taken_over_commits_none_of_its_rows() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "taken", &[local(ORDERS)]).await?;
    sqlx::raw_sql("CREATE TABLE charge (attempt int)").execute(&pool).await?;
    Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let (former, latter) = (jobs.queue(ORDERS.to_owned(), WorkerConfig::default()), jobs.queue(ORDERS.to_owned(), impatient()));
    let (stop, refusal) = (CancellationToken::new(), RefCell::new(None));
    let run = former.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
        let charged = delivery.complete_in_transaction(async |connection| {
            sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await?;
            sqlx::query("UPDATE jobs.job SET visible_at = jobs.now()").execute(&pool).await?;
            let taken = work(&latter).await.map_err(|failure| sqlx::Error::Protocol(failure.to_string()))?;
            taken.complete(Outcome::Completed).await.map_err(|failure| sqlx::Error::Protocol(failure.to_string()))
        });
        refusal.replace(charged.await.err());
        stop.cancel();
        Outcome::Completed
    });
    run.await?;
    let refusal = refusal.into_inner();
    assert!(matches!(&refusal, Some(StepError::Worker(lost)) if lost.code() == Some(ErrorCode::LeaseExpired)), "{refusal:?} for a job another worker finished");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM charge").fetch_one(&pool).await?, 0, "charges of the former holder");
    Ok(server.drop_database(&pool).await?)
}

// --- [LOCKS]

#[tokio::test]
async fn a_row_held_past_its_lease_delays_its_own_settlement_alone() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "held", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    for number in 0..3 {
        Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&number)?).await?;
    }
    let holder = jobs.queue(ORDERS.to_owned(), impatient());
    let [locked, sibling, renewed] = [work(&holder).await?, work(&holder).await?, work(&holder).await?];
    let mut transaction = pool.begin().await?;
    let id = locked.envelope().lease.id;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *transaction).await?;
    let mut completing = pin!(locked.complete(Outcome::Completed));
    let working = async {
        sibling.complete(Outcome::Completed).await?;
        until(&pool, format!("(SELECT visible_at + interval '1 s' < jobs.now() FROM jobs.job WHERE id = '{id}')")).await?;
        let stolen = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.lease('orders', ARRAY[uuidv7()], 5, '1 min', NULL)").fetch_one(&pool).await?;
        assert_eq!(stolen, 0, "jobs that went to a rival while their holder lives");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        early = &mut completing => return Err(format!("{early:?} while another transaction held the row").into()),
        worked = working => worked?,
    }
    transaction.rollback().await?;
    completing.await?;
    renewed.complete(Outcome::Completed).await?;
    let ended = sqlx::query_as::<_, (String, i32)>("SELECT outcome::text, attempt FROM jobs.job").fetch_all(&pool).await?;
    assert_eq!(ended, [("done".to_owned(), 1), ("done".to_owned(), 1), ("done".to_owned(), 1)], "each job ends in its first attempt");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_row_locked_for_a_moment_is_settled_before_the_next_poll() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "moment", &[local(ORDERS)]).await?;
    Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() });
    let held = work(&worker).await?;
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(held.envelope().lease.id).execute(&mut *transaction).await?;
    let releasing = async {
        sleep(Duration::from_millis(100)).await;
        transaction.rollback().await
    };
    let (completed, released) = timeout(Duration::from_secs(4), async { tokio::join!(held.complete(Outcome::Completed), releasing) }).await?;
    released?;
    completed?;
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::nobody_answered(false, 1)]
#[case::the_answer_was_there(true, 2)]
#[tokio::test]
async fn a_dropped_wait_keeps_its_attempt_open_until_the_store_has_decided(#[case] is_signalled: bool, #[case] attempt: u32) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "undecided", &[local(ORDERS)]).await?;
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let worker = Postgres::new(pool.clone(), schema.clone()).queue(ORDERS.to_owned(), WorkerConfig::default());
    let delivery = work(&worker).await?;
    let pay = || schema.queue(ORDERS).signal(&pool, "paid", &41);
    if is_signalled {
        pay().await?;
    }
    let mut holding = pool.begin().await?;
    let holder = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid() FROM jobs.job FOR UPDATE").fetch_one(&mut *holding).await?;
    let mut handling = pin!(delivery.handle(async |delivery| {
        tokio::select! {
            biased;
            waited = delivery.wait("paid", seconds(3_600)) => waited.map(drop),
            () = ready(()) => Ok(()),
        }
    }));
    tokio::select! {
        early = &mut handling => return Err(format!("{early:?} before the store answered").into()),
        waiting = until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {holder} = ANY(pg_blocking_pids(pid)))")) => waiting?,
    }
    holding.rollback().await?;
    match handling.await {
        Ok(ended) => assert_eq!((ended, is_signalled), (Settlement::Suspended, false)),
        Err(refused) => assert_matches!(refused, JobsError::UnfinishedStep { step, .. } if is_signalled && step == "paid"),
    }
    if !is_signalled {
        pay().await?;
    }
    let (resumed, _paid) = work(&worker).await?.wait("paid", seconds(3_600)).await?;
    assert_eq!(resumed.envelope().lease.attempt.get(), attempt, "the attempt that reads the answer");
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[tokio::test]
async fn a_wait_past_its_deadline_is_decided_by_the_signal_that_was_open_then(#[values(true, false)] commits: bool) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "signal", &[local(ORDERS)]).await?;
    let schema = Schema::default();
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    let mut paying = pool.begin().await?;
    schema.queue(ORDERS).signal(&mut *paying, "paid", &"in full").await?;
    let waited = async || match work(&worker).await?.wait("paid", seconds(1)).await {
        Ok((_resumed, received)) => Ok(Some(received)),
        Err(Pause::Suspended) => Ok(None),
        Err(Pause::Failed(error)) => Err(Box::<dyn Error>::from(error)),
    };
    let open = waited().await?;
    until(&pool, "(SELECT deadline < jobs.now() FROM jobs.workflow_step)").await?;
    let undecided = waited().await?;
    assert!(open.is_none() && undecided.is_none(), "{open:?} and {undecided:?} while the signal is uncommitted");
    if commits {
        paying.commit().await?
    } else {
        paying.rollback().await?
    }
    let decided = waited().await?;
    let is_expected = match &decided {
        Some(SignalResult::Signal(payment)) => commits && payment.get() == r#""in full""#,
        Some(SignalResult::Timeout) => !commits,
        None => false,
    };
    assert!(is_expected, "{decided:?} where committing is {commits}");
    Ok(server.drop_database(&pool).await?)
}

// --- [WAKING]

#[tokio::test]
async fn a_listening_worker_wakes_for_each_send_and_each_due_time_without_polling() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "wakes", &[local(ORDERS)]).await?;
    let config = WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).with_notifications(PgConnectOptions::clone(&pool.connect_options())).queue(ORDERS.to_owned(), config);
    for (number, delay) in [None, None, PositiveDuration::new(Duration::from_millis(100)), None].into_iter().enumerate() {
        let job = delay.into_iter().fold(NewJob::new(&number)?, NewJob::with_delay);
        let sending = async { Schema::default().queue(ORDERS).typed().send(&pool, &job).await.map_err(Box::<dyn Error>::from) };
        let (handed, sent) = tokio::join!(work(&worker), sending);
        let handed = handed?;
        assert_eq!(handed.envelope().lease.id, sent?, "the job handed over for send {number}");
        handed.complete(Outcome::Completed).await?;
    }
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "silent", &[local(ORDERS)]).await?;
    through_proxy(server.port, async |port, silent| {
        let through = reached(&pool, port);
        let working = PgPoolOptions::new().max_connections(1).connect_lazy_with(through.clone());
        let worker = Postgres::new(working, Schema::default()).with_notifications(through).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(4), ..WorkerConfig::default() });
        let sent = async {
            until(&pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND state = 'idle' AND query LIKE 'LISTEN%')").await?;
            silent.send_replace(());
            Ok::<_, Box<dyn Error>>(Schema::default().queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?)
        };
        let (handed, sent) = tokio::join!(work(&worker), sent);
        let handed = handed?;
        assert_eq!(handed.envelope().lease.id, sent?, "delivery over the replacement connections");
        handed.complete(Outcome::Completed).await?;
        closed(worker).await
    })
    .await?;
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn shutdown_recovers_an_unanswered_claim_before_spending_the_only_attempt() -> Result<(), Box<dyn Error>> {
    const HELD_IN_ITS_CLAIM: &str = "CREATE TABLE released ();
        CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN WHILE NOT EXISTS (SELECT FROM public.released) LOOP PERFORM pg_sleep(0.01); END LOOP; RETURN NULL; END $$;
        CREATE TRIGGER held AFTER UPDATE ON jobs.job FOR EACH ROW WHEN (NEW.delivery IS NOT NULL) EXECUTE FUNCTION hold()";
    const CLAIMING: &str = "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'PgSleep')";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "unanswered", &[local(ORDERS)]).await?;
    let id = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let short = impatient();
    let retry = RetryPolicy { attempts: NonZero::<u32>::MIN, ..short.retry };
    let config = WorkerConfig { version: Some("current".to_owned()), grace_period: short.poll_interval, lease: seconds(20), retry, ..short };
    sqlx::raw_sql(HELD_IN_ITS_CLAIM).execute(&pool).await?;
    through_proxy(server.port, async |port, silent| {
        let working = PgPoolOptions::new().connect_lazy_with(reached(&pool, port));
        let worker = Postgres::new(working, schema.clone()).queue(ORDERS.to_owned(), config.clone());
        tokio::select! {
            early = worker.poll(1) => return Err(format!("{early:?} while the claim was held").into()),
            claiming = until(&pool, CLAIMING) => claiming?,
        }
        silent.send_replace(());
        sqlx::query("INSERT INTO released DEFAULT VALUES").execute(&pool).await?;
        until(&pool, "EXISTS (SELECT FROM jobs.job WHERE delivery IS NOT NULL)").await?;
        closed(worker).await
    })
    .await?;
    assert_eq!(schema.queue(ORDERS).status(&pool, id).await?, Some(JobStatus::Pending { leased: false }));
    let next = Postgres::new(pool.clone(), schema).queue(ORDERS.to_owned(), config);
    let recovered = work(&next).await?;
    assert_eq!((recovered.envelope().lease.id, recovered.envelope().lease.attempt), (id, NonZero::<u32>::MIN));
    recovered.complete(Outcome::Completed).await?;
    closed(next).await?;
    Ok(server.drop_database(&pool).await?)
}

// --- [SCHEDULES]

#[tokio::test]
async fn replicas_in_postgresql_send_missed_times_once() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "schedule", &[local(ORDERS)]).await?;
    let store = Held { pool: pool.clone(), jobs: Postgres::new(pool.clone(), Schema::default()), name: ORDERS.to_owned() };
    replicas_send_missed_times_once(&store).await?;
    Ok(server.drop_database(&pool).await?)
}
