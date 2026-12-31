use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool};
use tokio::time::{pause, resume};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{ErrorCode, IntoOutcome, JobStatus, JobsError, NewJob, Outcome, Pause, PositiveDuration, Postgres, RetryPolicy, Settlement, SignalResult, StepError, Steps, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{installed, local};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{Database, SharedServer, unique, until};

use crate::{ONE_SLOT, seconds};

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";

struct Orders {
    database: Database,
    id: Uuid,
}

impl Orders {
    async fn open() -> Result<Self, Box<dyn Error>> {
        let database = installed(&SharedServer::of_this_run()?, ORDERS, &[local(ORDERS)]).await?;
        let id = send(&database.pool, ORDERS).await?;
        Ok(Self { database, id })
    }

    fn worker(&self, config: WorkerConfig) -> Worker { Postgres::new(self.database.pool.clone(), Schema::default()).queue(ORDERS.to_owned(), config) }
}

async fn send(pool: &PgPool, queue: &str) -> Result<Uuid, Box<dyn Error>> { Ok(Schema::default().queue(queue).typed().send(pool, &NewJob::new(&1)?).await?) }

fn impatient() -> WorkerConfig {
    let moment = const { PositiveDuration::new(Duration::from_millis(20)).unwrap() };
    WorkerConfig { lease: seconds(1), poll_interval: moment, retry: RetryPolicy { attempts: NonZero::<u32>::MAX, initial: moment, cap: moment, ..RetryPolicy::default() }, ..WorkerConfig::default() }
}

fn reached(pool: &PgPool, port: u16) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()).port(port) }

async fn charged(worker: Worker, pool: &PgPool, queue: &str) -> Result<(), Box<dyn Error>> {
    let (mut finished, misreported) = (Ok(()), RefCell::new(Vec::new()));
    let stop = async { finished = until(pool, format!("NOT EXISTS (SELECT FROM jobs.job WHERE queue = '{queue}' AND finished_at IS NULL)")).await };
    let run = worker.run(ONE_SLOT, stop, async |mut delivery| {
        let reserve =
            async |_: &mut Steps, connection: &mut PgConnection| sqlx::query_scalar::<_, i64>("INSERT INTO reserved (queue) VALUES ($1) RETURNING id").bind(queue).fetch_one(connection).await;
        let Ok(receipt) = delivery.step_in_transaction("reserve", reserve).await else { return Outcome::Retry { delay: None, reason: None } };
        let charge = async |connection: &mut PgConnection| sqlx::query("INSERT INTO charged VALUES ($1)").bind(receipt).execute(connection).await.map(drop);
        let Err(failure) = delivery.complete_in_transaction(charge).await else { return Outcome::Completed };
        let is_committed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM charged WHERE receipt = $1)").bind(receipt).fetch_one(pool).await;
        misreported.borrow_mut().extend((!matches!(is_committed, Ok(false))).then_some(failure));
        Outcome::Retry { delay: None, reason: None }
    });
    run.await?;
    assert!(misreported.borrow().is_empty(), "charges that stand and were reported as failed: {misreported:?}");
    finished
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSACTIONS]

#[rstest]
#[tokio::test]
async fn a_handlers_rows_and_its_completion_commit_once_whichever_answer_is_lost(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    const COMMITTED: &str = "SELECT (SELECT count(*) FROM reserved WHERE queue = $1), (SELECT count(*) FROM charged JOIN reserved ON receipt = id WHERE queue = $1)";
    let server = SharedServer::of_this_run()?;
    let Database { pool, .. } = &installed(&server, "charges", &[]).await?;
    sqlx::raw_sql("CREATE TABLE reserved (id bigint GENERATED ALWAYS AS IDENTITY, queue text); CREATE TABLE charged (receipt bigint)").execute(pool).await?;
    let swept = sweep(fault, 12, async |point| {
        let queue = unique(ORDERS);
        Schema::default().define(pool, &local(&queue)).await?;
        let id = send(pool, &queue).await?;
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), point).await?;
        let worker = |port| Postgres::new(PgPoolOptions::new().max_connections(2).connect_lazy_with(reached(pool, port)), Schema::default()).queue(queue.clone(), impatient());
        if point.run(charged(worker(port), pool, &queue)).await.transpose()?.is_none() {
            charged(worker(server.port.get()), pool, &queue).await?;
        }
        assert_eq!(sqlx::query_as::<_, (i64, i64)>(COMMITTED).bind(&queue).fetch_one(pool).await?, (1, 1), "one reservation and its charge, {point}");
        assert_matches!(Schema::default().queue(&queue).status(pool, id).await?, Some(JobStatus::Completed { .. }), "{point}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_commit_that_nobody_can_confirm_is_reported_as_unknown_though_it_stands() -> Result<(), Box<dyn Error>> {
    const HELD_AT_COMMIT: &str = "CREATE TABLE charge (id int);
        CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock(1); RETURN NULL; END $$;
        CREATE CONSTRAINT TRIGGER held AFTER INSERT ON charge DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION hold()";
    const COMMITTING: &str = "EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database WHERE d.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted)";
    let orders = Orders::open().await?;
    sqlx::raw_sql(HELD_AT_COMMIT).execute(&orders.database.pool).await?;
    let (port, proxy) = wire::postgres(format!("127.0.0.1:{}", orders.database.server.port), &Failpoint::off()).await?;
    let through = PgPoolOptions::new().max_connections(1).connect_lazy_with(reached(&orders.database.pool, port));
    let worker = Postgres::new(through, Schema::default()).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(600), ..WorkerConfig::default() });
    let delivery = work(&worker).await?;
    let mut holding = orders.database.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *holding).await?;
    let charging = delivery.complete_in_transaction(async |connection| sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await.map(drop));
    let losing = async {
        until(&orders.database.pool, COMMITTING).await?;
        drop(proxy);
        holding.rollback().await?;
        until(&orders.database.pool, "EXISTS (SELECT FROM charge)").await?;
        pause();
        Ok::<_, Box<dyn Error>>(())
    };
    let (charged, lost) = tokio::join!(charging, losing);
    lost?;
    resume();
    assert_matches!(charged, Err(StepError::Worker(JobsError::CommitUnknown { .. })));
    Ok(())
}

#[tokio::test]
async fn a_completion_dropped_halfway_rolls_back_and_frees_the_only_connection_for_a_retry() -> Result<(), Box<dyn Error>> {
    let (orders, stop) = (Orders::open().await?, CancellationToken::new());
    sqlx::raw_sql("CREATE TABLE charge (attempt bigint)").execute(&orders.database.pool).await?;
    let single = PgPoolOptions::new().max_connections(1).connect_lazy_with(PgConnectOptions::clone(&orders.database.pool.connect_options()));
    let worker = Postgres::new(single, Schema::default()).queue(ORDERS.to_owned(), impatient());
    let run = worker.run(ONE_SLOT, stop.cancelled(), async |delivery| {
        let is_first = delivery.envelope().lease.attempt.get() == 1;
        let charge = delivery.complete_in_transaction(async |connection| {
            sqlx::query("INSERT INTO charge SELECT attempt FROM jobs.job").execute(&mut *connection).await?;
            sqlx::query("SELECT pg_sleep(60) WHERE $1").bind(is_first).execute(connection).await.map(drop)
        });
        let sleeping = until(&orders.database.pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'PgSleep')");
        tokio::select! {
            settled = charge => {
                stop.cancel();
                settled.into_outcome()
            }
            Ok(()) = sleeping, if is_first => Outcome::Completed,
        }
    });
    run.await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT attempt FROM charge").fetch_all(&orders.database.pool).await?, [2]);
    assert_matches!(Schema::default().queue(ORDERS).status(&orders.database.pool, orders.id).await?, Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test]
async fn a_handler_whose_job_was_taken_over_commits_none_of_its_rows() -> Result<(), Box<dyn Error>> {
    let orders = Orders::open().await?;
    sqlx::raw_sql("CREATE TABLE charge (id int)").execute(&orders.database.pool).await?;
    let (former, latter) = (orders.worker(WorkerConfig::default()), orders.worker(impatient()));
    let refused = work(&former).await?.complete_in_transaction(async |connection| -> Result<(), Box<dyn Error>> {
        sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await?;
        sqlx::query("UPDATE jobs.job SET visible_at = jobs.now()").execute(&orders.database.pool).await?;
        Ok(work(&latter).await?.complete(Outcome::Completed).await?)
    });
    assert_matches!(refused.await, Err(StepError::Worker(lost)) if lost.code() == Some(ErrorCode::LeaseExpired), "for a job another worker finished");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM charge").fetch_one(&orders.database.pool).await?, 0, "charges of the former holder");
    Ok(())
}

// --- [LOCKS]

#[tokio::test]
async fn a_row_held_past_its_lease_delays_its_own_settlement_alone() -> Result<(), Box<dyn Error>> {
    let orders = Orders::open().await?;
    for _ in 0..2 {
        send(&orders.database.pool, ORDERS).await?;
    }
    let holder = orders.worker(impatient());
    let [locked, sibling, renewed] = [work(&holder).await?, work(&holder).await?, work(&holder).await?];
    let mut transaction = orders.database.pool.begin().await?;
    let id = locked.envelope().lease.id;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *transaction).await?;
    let mut completing = pin!(locked.complete(Outcome::Completed));
    let working = async {
        sibling.complete(Outcome::Completed).await?;
        until(&orders.database.pool, format!("(SELECT visible_at + interval '1 s' < jobs.now() FROM jobs.job WHERE id = '{id}')")).await?;
        let stolen = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.lease('orders', ARRAY[uuidv7()], 5, '1 min', NULL)").fetch_one(&orders.database.pool).await?;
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
    let ended = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.job WHERE outcome = 'done' AND attempt = 1").fetch_one(&orders.database.pool).await?;
    assert_eq!(ended, 3, "jobs that end in their first attempt");
    Ok(())
}

#[rstest]
#[case::nobody_answered(false, 1)]
#[case::the_answer_was_there(true, 2)]
#[tokio::test]
async fn a_dropped_wait_keeps_its_attempt_open_until_the_store_has_decided(#[case] is_signalled: bool, #[case] attempt: u32) -> Result<(), Box<dyn Error>> {
    let orders = Orders::open().await?;
    let worker = orders.worker(WorkerConfig::default());
    let delivery = work(&worker).await?;
    let pay = async || Schema::default().queue(ORDERS).signal(&orders.database.pool, "paid", &41).await;
    if is_signalled {
        pay().await?;
    }
    let mut holding = orders.database.pool.begin().await?;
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
        waiting = until(&orders.database.pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {holder} = ANY(pg_blocking_pids(pid)))")) => waiting?,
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
    Ok(())
}

#[rstest]
#[case::committed("COMMIT", Some(r#""in full""#))]
#[case::rolled_back("ROLLBACK", None)]
#[tokio::test]
async fn a_wait_past_its_deadline_is_decided_by_the_signal_that_was_open_then(#[case] ending: &'static str, #[case] payment: Option<&str>) -> Result<(), Box<dyn Error>> {
    let orders = Orders::open().await?;
    let worker = orders.worker(WorkerConfig::default());
    let mut paying = orders.database.pool.acquire().await?;
    sqlx::raw_sql("BEGIN").execute(&mut *paying).await?;
    Schema::default().queue(ORDERS).signal(&mut *paying, "paid", &"in full").await?;
    let wait = async || Ok::<_, JobsError>(work(&worker).await?.wait("paid", seconds(1)).await);
    let open = wait().await?;
    until(&orders.database.pool, "(SELECT deadline < jobs.now() FROM jobs.workflow_step)").await?;
    let undecided = wait().await?;
    assert_matches!((open, undecided), (Err(Pause::Suspended), Err(Pause::Suspended)), "while the signal is uncommitted");
    sqlx::raw_sql(ending).execute(&mut *paying).await?;
    let received = match wait().await??.1 {
        SignalResult::Signal(payment) => Some(payment.get().to_owned()),
        SignalResult::Timeout => None,
    };
    assert_eq!(received.as_deref(), payment, "after {ending}");
    Ok(())
}

// --- [CONNECTIONS]

#[tokio::test]
async fn a_listening_worker_wakes_for_each_send_and_each_due_time_without_polling() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let schema = Schema::default();
    let Database { pool, .. } = &installed(&server, "wakes", &[local(ORDERS)]).await?;
    let config = WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).with_notifications(PgConnectOptions::clone(&pool.connect_options())).queue(ORDERS.to_owned(), config);
    for (number, delay) in [None, None, PositiveDuration::new(Duration::from_millis(100)), None].into_iter().enumerate() {
        let job = delay.into_iter().fold(NewJob::new(&number)?, NewJob::with_delay);
        let (handed, sent) = tokio::join!(work(&worker), schema.queue(ORDERS).typed().send(pool, &job));
        let handed = handed?;
        assert_eq!(handed.envelope().lease.id, sent?, "the job handed over for send {number}");
        handed.complete(Outcome::Completed).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Box<dyn Error>> {
    let (server, point) = (SharedServer::of_this_run()?, Failpoint::off());
    let Database { pool, .. } = &installed(&server, "silent", &[local(ORDERS)]).await?;
    let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), &point).await?;
    let through = reached(pool, port);
    let working = PgPoolOptions::new().max_connections(1).connect_lazy_with(through.clone());
    let worker = Postgres::new(working, Schema::default()).with_notifications(through).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(4), ..WorkerConfig::default() });
    let sending = async {
        until(pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND state = 'idle' AND query LIKE 'LISTEN%')").await?;
        point.silence();
        send(pool, ORDERS).await
    };
    let (handed, sent) = tokio::join!(work(&worker), sending);
    let handed = handed?;
    assert_eq!(handed.envelope().lease.id, sent?, "delivery over the replacement connections");
    handed.complete(Outcome::Completed).await?;
    Ok(worker.close().await?)
}

#[tokio::test]
async fn shutdown_recovers_an_unanswered_claim_before_spending_the_only_attempt() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql SET lock_timeout = 0 AS $$ BEGIN PERFORM pg_advisory_xact_lock_shared(7); RETURN NULL; END $$;
        CREATE TRIGGER held AFTER UPDATE ON jobs.job FOR EACH ROW WHEN (NEW.delivery IS NOT NULL) EXECUTE FUNCTION hold()";
    let (orders, point) = (Orders::open().await?, Failpoint::off());
    let Database { pool, server, .. } = &orders.database;
    let config = WorkerConfig { grace_period: seconds(1), lease: seconds(20), retry: RetryPolicy { attempts: NonZero::<u32>::MIN, ..RetryPolicy::default() }, ..WorkerConfig::default() };
    let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), &point).await?;
    let worker = Postgres::new(PgPoolOptions::new().connect_lazy_with(reached(pool, port)), Schema::default()).queue(ORDERS.to_owned(), config.clone());
    sqlx::raw_sql(HELD).execute(pool).await?;
    let mut holding = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7)").execute(&mut *holding).await?;
    tokio::select! {
        early = worker.poll(1) => return Err(format!("{early:?} while the claim was held").into()),
        claiming = until(pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'advisory')") => claiming?,
    }
    point.silence();
    holding.rollback().await?;
    until(pool, "EXISTS (SELECT FROM jobs.job WHERE delivery IS NOT NULL)").await?;
    worker.close().await?;
    assert_eq!(Schema::default().queue(ORDERS).status(pool, orders.id).await?, Some(JobStatus::Pending { leased: false }));
    let recovered = work(&orders.worker(config)).await?.envelope().lease;
    assert_eq!((recovered.id, recovered.attempt), (orders.id, NonZero::<u32>::MIN), "the job and its only attempt");
    Ok(())
}
