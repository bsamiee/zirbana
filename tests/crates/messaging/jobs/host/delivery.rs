use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use rstest::rstest;
use sqlx::PgConnection;
use sqlx::postgres::PgPoolOptions;
use tokio::time::{pause, resume};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{CancellationReason, ErrorCode, IntoOutcome, JobStatus, JobsError, NewJob, Outcome, PositiveDuration, Postgres, RetryPolicy, SignalResult, Steps, Worker, WorkerConfig};
use zirbana_jobs_tests::postgres::{Jobs, local};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{unique, until};

use super::ORDERS;
use crate::{ONE_SLOT, seconds};

// --- [VALUES] --------------------------------------------------------------------------

const MOMENT: PositiveDuration = PositiveDuration::new(Duration::from_millis(20)).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

fn upstream(jobs: &Jobs) -> String { format!("127.0.0.1:{}", jobs.login().get_port()) }

async fn charged(worker: Worker, jobs: &Jobs, queue: &str) -> Result<(), Box<dyn Error>> {
    let (mut finished, misreported) = (Ok(()), RefCell::new(Vec::new()));
    let stop = async { finished = until(jobs.pool(), format!("NOT EXISTS (SELECT FROM jobs.job WHERE queue = '{queue}' AND finished_at IS NULL)")).await };
    let run = worker.run(ONE_SLOT, stop, async |mut delivery| {
        let reserve = async |_: &mut Steps, connection: &mut PgConnection| {
            Ok::<_, JobsError>(sqlx::query_scalar::<_, i64>("INSERT INTO reserved (queue) VALUES ($1) RETURNING id").bind(queue).fetch_one(connection).await?)
        };
        let Ok(receipt) = delivery.step_in_transaction("reserve", reserve).await else { return Outcome::Retry { delay: None, reason: None } };
        let charge = async |connection: &mut PgConnection| Ok::<_, JobsError>(sqlx::query("INSERT INTO charged VALUES ($1)").bind(receipt).execute(connection).await.map(drop)?);
        let Err(failure) = delivery.complete_in_transaction(charge).await else { return Outcome::Completed };
        let is_committed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM charged WHERE receipt = $1)").bind(receipt).fetch_one(jobs.pool()).await;
        misreported.borrow_mut().extend((!matches!(is_committed, Ok(false))).then_some(failure));
        Outcome::Retry { delay: None, reason: None }
    });
    run.await?;
    assert!(misreported.borrow().is_empty(), "charges that stand and were reported as failed: {misreported:?}");
    finished
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn ordered() -> Result<(Jobs, Uuid), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let id = jobs.send(ORDERS, 1).await?;
    Ok((jobs, id))
}

fn through(jobs: &Jobs, port: u16, connections: u32) -> Postgres { Postgres::new(PgPoolOptions::new().max_connections(connections).connect_lazy_with(jobs.login().port(port)), Schema::default()) }

fn impatient() -> WorkerConfig {
    WorkerConfig { lease: seconds(1), poll_interval: MOMENT, retry: RetryPolicy { attempts: NonZero::<u32>::MAX, initial: MOMENT, cap: MOMENT, ..RetryPolicy::default() }, ..WorkerConfig::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSACTIONS]

#[rstest]
#[tokio::test]
async fn a_handlers_rows_and_its_completion_commit_once_whichever_answer_is_lost(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    const COMMITTED: &str = "SELECT (SELECT count(*) FROM reserved WHERE queue = $1), (SELECT count(*) FROM charged JOIN reserved ON receipt = id WHERE queue = $1)";
    let jobs = Jobs::of(&[]).await?;
    jobs.execute("CREATE TABLE reserved (id bigint GENERATED ALWAYS AS IDENTITY, queue text); CREATE TABLE charged (receipt bigint)").await?;
    let swept = sweep(fault, 12, async |point| {
        let queue = unique(ORDERS);
        jobs.schema().define(jobs.pool(), &local(&queue)).await?;
        let id = jobs.send(&queue, 1).await?;
        let (port, _proxy) = wire::postgres(upstream(&jobs), point).await?;
        let worker = |port| through(&jobs, port, 2).queue(queue.clone(), impatient());
        if point.run(charged(worker(port), &jobs, &queue)).await.transpose()?.is_none() {
            charged(worker(jobs.login().get_port()), &jobs, &queue).await?;
        }
        assert_eq!(sqlx::query_as::<_, (i64, i64)>(COMMITTED).bind(&queue).fetch_one(jobs.pool()).await?, (1, 1), "one reservation and its charge, {point}");
        assert_matches!(jobs.queue(&queue).status(jobs.pool(), id).await?, Some(JobStatus::Completed { .. }), "{point}");
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await?)
}

#[tokio::test]
async fn a_commit_that_nobody_can_confirm_is_reported_as_unknown_though_it_stands() -> Result<(), Box<dyn Error>> {
    const HELD_AT_COMMIT: &str = "CREATE TABLE charge (id int);
        CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock(1); RETURN NULL; END $$;
        CREATE CONSTRAINT TRIGGER held AFTER INSERT ON charge DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION hold()";
    let (jobs, _id) = ordered().await?;
    jobs.execute(HELD_AT_COMMIT).await?;
    let (port, proxy) = wire::postgres(upstream(&jobs), &Failpoint::off()).await?;
    let worker = through(&jobs, port, 1).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(600), ..WorkerConfig::default() });
    let delivery = work(&worker).await?;
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *holding).await?;
    let charging = delivery.complete_in_transaction(async |connection| Ok::<_, JobsError>(sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await.map(drop)?));
    let losing = async {
        until(jobs.pool(), "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'advisory')").await?;
        drop(proxy);
        holding.rollback().await?;
        until(jobs.pool(), "EXISTS (SELECT FROM charge)").await?;
        pause();
        Ok::<_, Box<dyn Error>>(())
    };
    let (charged, lost) = tokio::join!(charging, losing);
    lost?;
    resume();
    assert_matches!(charged, Err(JobsError::CommitUnknown { .. }));
    Ok(())
}

#[tokio::test]
async fn a_completion_dropped_halfway_rolls_back_and_frees_the_only_connection_for_a_retry() -> Result<(), Box<dyn Error>> {
    let ((jobs, id), stop) = (ordered().await?, CancellationToken::new());
    jobs.execute("CREATE TABLE charge (attempt int)").await?;
    let worker = through(&jobs, jobs.login().get_port(), 1).queue(ORDERS.to_owned(), impatient());
    let run = worker.run(ONE_SLOT, stop.cancelled(), async |delivery| {
        let is_first = delivery.envelope().lease.attempt.get() == 1;
        let charge = delivery.complete_in_transaction(async |connection| {
            sqlx::query("INSERT INTO charge SELECT attempt FROM jobs.job").execute(&mut *connection).await?;
            Ok::<_, JobsError>(sqlx::query("SELECT pg_sleep(60) WHERE $1").bind(is_first).execute(connection).await.map(drop)?)
        });
        let sleeping = until(jobs.pool(), "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'PgSleep')");
        tokio::select! {
            settled = charge => {
                stop.cancel();
                settled.into_outcome()
            }
            Ok(()) = sleeping, if is_first => Outcome::Completed,
        }
    });
    run.await?;
    assert_eq!(jobs.value::<Vec<i32>>("SELECT array_agg(attempt) FROM charge").await?, [2]);
    assert_matches!(jobs.queue(ORDERS).status(jobs.pool(), id).await?, Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test]
async fn a_handler_whose_job_was_taken_over_commits_none_of_its_rows() -> Result<(), Box<dyn Error>> {
    let (jobs, _id) = ordered().await?;
    jobs.execute("CREATE TABLE charge (id int)").await?;
    let (former, latter) = (jobs.worker(ORDERS, WorkerConfig::default()), jobs.worker(ORDERS, impatient()));
    let refused = work(&former).await?.complete_in_transaction(async |connection| -> Result<(), Box<dyn Error>> {
        sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await?;
        jobs.execute("UPDATE jobs.job SET visible_at = jobs.now()").await?;
        Ok(work(&latter).await?.complete(Outcome::Completed).await?)
    });
    let refusal = refused.await.err().and_then(|error| error.downcast_ref::<JobsError>().and_then(JobsError::code));
    assert_eq!(refusal, Some(ErrorCode::LeaseExpired), "for a job another worker finished");
    assert_eq!(jobs.value::<i64>("SELECT count(*) FROM charge").await?, 0, "charges of the former holder");
    Ok(())
}

// --- [LOCKS]

#[tokio::test]
async fn a_row_held_past_its_lease_delays_its_own_settlement_alone() -> Result<(), Box<dyn Error>> {
    let (jobs, _id) = ordered().await?;
    jobs.send_all(ORDERS, 0..2).await?;
    let holder = jobs.worker(ORDERS, impatient());
    let [locked, sibling, renewed] = [work(&holder).await?, work(&holder).await?, work(&holder).await?];
    let mut transaction = jobs.pool().begin().await?;
    let id = locked.envelope().lease.id;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *transaction).await?;
    let mut completing = pin!(locked.complete(Outcome::Completed));
    let working = async {
        sibling.complete(Outcome::Completed).await?;
        until(jobs.pool(), format!("(SELECT visible_at + interval '1 s' < jobs.now() FROM jobs.job WHERE id = '{id}')")).await?;
        assert_eq!(jobs.lease(ORDERS, None, &WorkerConfig::default()).await?, None, "a job that went to a rival while its holder lives");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        early = &mut completing => return Err(format!("{early:?} while another transaction held the row").into()),
        worked = working => worked?,
    }
    transaction.rollback().await?;
    completing.await?;
    renewed.complete(Outcome::Completed).await?;
    assert_eq!(jobs.value::<i64>("SELECT count(*) FROM jobs.job WHERE outcome = 'done' AND attempt = 1").await?, 3, "jobs that end in their first attempt");
    Ok(())
}

#[rstest]
#[case::nobody_answered(false, 1)]
#[case::the_answer_was_there(true, 2)]
#[tokio::test]
async fn a_dropped_wait_keeps_its_attempt_open_until_the_store_has_decided(#[case] is_signalled: bool, #[case] attempt: u32) -> Result<(), Box<dyn Error>> {
    let (jobs, _id) = ordered().await?;
    let worker = jobs.worker(ORDERS, WorkerConfig::default());
    let delivery = work(&worker).await?;
    let pay = async || jobs.queue(ORDERS).signal(jobs.pool(), "paid", &41).await;
    if is_signalled {
        pay().await?;
    }
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT FROM jobs.job FOR UPDATE").execute(&mut *holding).await?;
    let handling = delivery.handle(async |delivery| {
        tokio::select! {
            biased;
            waited = delivery.wait("paid", seconds(3_600)) => waited.map(drop),
            () = ready(()) => Ok(()),
        }
    });
    match jobs.blocked_by(&mut holding, "ROLLBACK", handling).await? {
        Err(JobsError::Revoked { reason, .. }) => assert_eq!((reason, is_signalled), (CancellationReason::Suspended, false)),
        ended => assert_matches!(ended, Err(JobsError::UnfinishedStep { step, .. }) if is_signalled && step == "paid"),
    }
    if !is_signalled {
        pay().await?;
    }
    let (resumed, _paid) = work(&worker).await?.wait("paid", seconds(3_600)).await?;
    assert_eq!(resumed.envelope().lease.attempt.get(), attempt, "the attempt that reads the answer");
    Ok(())
}

#[tokio::test]
async fn a_result_the_store_cannot_take_before_its_attempt_ends_is_there_for_the_next() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock_shared(7); RETURN NEW; END $$;
        CREATE TRIGGER held BEFORE UPDATE ON jobs.workflow_step FOR EACH ROW WHEN (NEW.result IS NOT NULL) EXECUTE FUNCTION hold()";
    let (jobs, _id) = ordered().await?;
    jobs.execute(HELD).await?;
    let worker = jobs.worker(ORDERS, WorkerConfig { timeout: Some(seconds(1)), grace_period: MOMENT, ..WorkerConfig::default() });
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7)").execute(&mut *holding).await?;
    let charging = work(&worker).await?.handle(async |mut delivery| {
        let _cancellation = delivery.cancellation();
        delivery.step("charge", async |_| Ok::<_, JobsError>(41)).await.map(drop)
    });
    let ended = jobs.blocked_by(&mut holding, "SELECT pg_sleep(3); ROLLBACK", charging).await?;
    assert_matches!(ended, Err(JobsError::Revoked { reason: CancellationReason::Timeout, .. }));
    let mut retried = work(&worker).await?;
    let charged = retried.step("charge", async |_| Ok::<_, JobsError>(0)).await?;
    assert_eq!((retried.envelope().lease.attempt.get(), charged), (2, 41), "the next attempt, and the charge that it reads");
    Ok(())
}

#[rstest]
#[case::committed("COMMIT", Some(r#""in full""#))]
#[case::rolled_back("ROLLBACK", None)]
#[tokio::test]
async fn a_wait_past_its_deadline_is_decided_by_the_signal_that_was_open_then(#[case] ending: &'static str, #[case] payment: Option<&str>) -> Result<(), Box<dyn Error>> {
    let (jobs, _id) = ordered().await?;
    let (worker, mut paying) = (jobs.worker(ORDERS, WorkerConfig::default()), jobs.pool().begin().await?);
    jobs.queue(ORDERS).signal(&mut *paying, "paid", &"in full").await?;
    let wait = async || Ok::<_, JobsError>(work(&worker).await?.wait("paid", seconds(1)).await);
    let open = wait().await?;
    until(jobs.pool(), "(SELECT deadline < jobs.now() FROM jobs.workflow_step)").await?;
    for waited in [open, wait().await?] {
        assert_matches!(waited, Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }), "while the signal is uncommitted");
    }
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
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let config = WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() };
    let worker = jobs.postgres.clone().with_notifications(jobs.login()).queue(ORDERS.to_owned(), config);
    for (number, delay) in [None, None, PositiveDuration::new(Duration::from_millis(100)), None].into_iter().enumerate() {
        let job = NewJob::new(&number)?.with_delay(delay);
        let (handed, sent) = tokio::join!(work(&worker), jobs.queue(ORDERS).typed().send(jobs.pool(), &job));
        let handed = handed?;
        assert_eq!(handed.envelope().lease.id, sent?, "the job handed over for send {number}");
        handed.complete(Outcome::Completed).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Box<dyn Error>> {
    let (jobs, point) = (Jobs::of(&[local(ORDERS)]).await?, Failpoint::off());
    let (port, _proxy) = wire::postgres(upstream(&jobs), &point).await?;
    let worker = through(&jobs, port, 1).with_notifications(jobs.login().port(port)).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(4), ..WorkerConfig::default() });
    let sending = async {
        until(jobs.pool(), "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND state = 'idle' AND query LIKE 'LISTEN%')").await?;
        point.silence();
        jobs.send(ORDERS, 1).await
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
    let ((jobs, id), point) = (ordered().await?, Failpoint::off());
    let config = WorkerConfig { grace_period: seconds(1), lease: seconds(20), retry: RetryPolicy { attempts: NonZero::<u32>::MIN, ..RetryPolicy::default() }, ..WorkerConfig::default() };
    let (port, _proxy) = wire::postgres(upstream(&jobs), &point).await?;
    let worker = through(&jobs, port, 10).queue(ORDERS.to_owned(), config.clone());
    jobs.execute(HELD).await?;
    let mut holding = jobs.pool().begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7)").execute(&mut *holding).await?;
    tokio::select! {
        early = worker.poll(1) => return Err(format!("{early:?} while the claim was held").into()),
        claiming = until(jobs.pool(), "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'advisory')") => claiming?,
    }
    point.silence();
    holding.rollback().await?;
    until(jobs.pool(), "EXISTS (SELECT FROM jobs.job WHERE delivery IS NOT NULL)").await?;
    worker.close().await?;
    assert_eq!(jobs.queue(ORDERS).status(jobs.pool(), id).await?, Some(JobStatus::Pending { leased: false }));
    let recovered = work(&jobs.worker(ORDERS, config)).await?.envelope().lease;
    assert_eq!((recovered.id, recovered.attempt), (id, NonZero::<u32>::MIN), "the job and its only attempt");
    Ok(())
}
