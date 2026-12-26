use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io;

use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{
    DeadLetterCause, DeadLetterFilter, JobStatus, JobsError, MissedTimes, NewJob, Outcome, PositiveDuration, Postgres, Replay, RetryPolicy, SignalResult, StepError, Worker, WorkerConfig, WorkerEvent,
};
use zirbana_jobs_tests::schedules::replicas_send_missed_times_once;
use zirbana_jobs_tests::work;

use super::queue::{Held, installed, local};
use super::server::until;
use crate::support::{shared, unique};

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
    let run = worker.run(const { NonZero::new(3).unwrap() }, async { drop(stopped.await) }, async |delivery| {
        let first = delivery.envelope().lease.attempt.get() == 1;
        let kind = delivery.envelope().decode::<&str>().unwrap_or_default();
        let reserved = delivery.step_in_transaction("reserve", async |connection| {
            sqlx::query_scalar::<_, i64>("INSERT INTO reserved (queue, kind) VALUES ($1, $2) RETURNING id").bind(queue).bind(kind).fetch_one(connection).await
        });
        let Ok(receipt) = reserved.await else { return Outcome::Retry { delay: None, reason: None } };
        let writes = Cell::new(0);
        let post = async |connection: &mut PgConnection| {
            writes.update(|count| count + 1);
            sqlx::query("INSERT INTO charged (queue, kind, receipt) VALUES ($1, $2, $3)").bind(queue).bind(kind).bind(receipt).execute(&mut *connection).await?;
            match kind {
                "fails" if first => Err(sqlx::Error::RowNotFound),
                "outlasts its lease" => sqlx::query("SELECT pg_sleep(3)").execute(connection).await.map(drop),
                _ => Ok(()),
            }
        };
        let charge = || delivery.complete_in_transaction(&post);
        let posted = match kind {
            "competing" => {
                let (original, duplicate) = tokio::join!(biased; charge(), charge());
                if writes.get() != 1 || !matches!(duplicate, Err(StepError::Worker(JobsError::UnsupportedOperation { .. }))) {
                    misreported.borrow_mut().push(format!("{} charge callbacks and a duplicate completion of {duplicate:?}", writes.get()));
                }
                original
            }
            _ => charge().await,
        };
        let Err(failure) = posted else { return Outcome::Completed };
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

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSACTIONS]

#[rstest]
#[tokio::test]
async fn a_handlers_rows_and_its_completion_commit_once_whichever_answer_is_lost(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "charges", &[]).await?;
    sqlx::raw_sql(LEDGER).execute(&pool).await?;
    let upstream = format!("127.0.0.1:{}", server.port);
    let swept = sweep(fault, 12, async |line| {
        let queue = unique(ORDERS);
        Schema::default().define(&pool, &local(&queue)).await?;
        let id = Schema::default().send(&pool, &queue, &NewJob::new(&"plain")?).await?;
        let (port, _proxy) = wire::postgres(upstream.clone(), line).await?;
        let open = |options| PgPoolOptions::new().max_connections(2).connect_lazy_with(options);
        let first = Postgres::new(open(reached(&pool, port)), Schema::default()).queue(queue.clone(), impatient());
        let ended = line.until_killed(charged(first, &pool, &queue)).await.transpose()?;
        if ended.is_none() {
            charged(Postgres::new(open(reached(&pool, server.port.get())), Schema::default()).queue(queue.clone(), impatient()), &pool, &queue).await?;
        }
        assert_eq!(ledger(&pool, &queue).await?, [("plain".to_owned(), 1, 1)], "one reservation and its charge, {line}");
        let status = Schema::default().status(&pool, &queue, id).await?;
        assert!(matches!(status, Some(JobStatus::Completed { .. })), "{status:?}, {line}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn every_finished_job_has_its_rows_once_beside_failing_effects_and_rival_workers() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "rivals", &[local(ORDERS)]).await?;
    sqlx::raw_sql(LEDGER).execute(&pool).await?;
    let jobs = [("competing", 1), ("fails", 2), ("outlasts its lease", 1)];
    for (kind, _) in jobs {
        Schema::default().send(&pool, ORDERS, &NewJob::new(&kind)?).await?;
    }
    let worker = || Postgres::new(PgPoolOptions::new().max_connections(3).connect_lazy_with(reached(&pool, server.port.get())), Schema::default()).queue(ORDERS.to_owned(), impatient());
    let (one, two) = tokio::join!(charged(worker(), &pool, ORDERS), charged(worker(), &pool, ORDERS));
    one?;
    two?;
    assert_eq!(ledger(&pool, ORDERS).await?, jobs.map(|(kind, _)| (kind.to_owned(), 1, 1)), "reservations and charges of each job");
    let attempts = sqlx::query_as::<_, (String, i32)>("SELECT message #>> '{}', attempt FROM jobs.job ORDER BY 1").fetch_all(&pool).await?;
    assert_eq!(attempts, jobs.map(|(kind, count)| (kind.to_owned(), count)), "attempts of each job");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn replaying_a_parent_keeps_repeated_charges_apart_from_the_outer_charge() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "nested", &[local(ORDERS)]).await?;
    sqlx::raw_sql("CREATE TABLE charge (amount int)").execute(&pool).await?;
    let order = NewJob::new(&"split order")?.with_key("order-7".to_owned()).with_key_retention(PositiveDuration::week());
    let id = schema.send(&pool, ORDERS, &order).await?;
    let jobs = Postgres::new(pool.clone(), schema.clone());
    let process = async |outcome: Outcome| -> Result<_, Box<dyn Error>> {
        let (stop, seen) = (CancellationToken::new(), Cell::new(None));
        let worker = jobs.queue(ORDERS.to_owned(), WorkerConfig::default());
        let run = worker.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
            let charge = async |amount: i32| {
                delivery
                    .step_in_transaction("charge", async |connection| sqlx::query_scalar::<_, i32>("INSERT INTO charge VALUES ($1) RETURNING amount").bind(amount).fetch_one(connection).await)
                    .await
            };
            let split = async |amount| delivery.step("order", async || charge(amount).await).await;
            let receipts = async { Ok::<_, Box<dyn Error>>([split(2).await?, split(5).await?, charge(11).await?]) };
            seen.set(Some(receipts.await));
            stop.cancel();
            outcome.clone()
        });
        timeout(Duration::from_secs(30), run).await??;
        seen.into_inner().ok_or("worker stopped without handling the order")?
    };
    let reason = "delivery address missing";
    let first = process(Outcome::Failed { reason: Some(reason.to_owned()) }).await?;
    let failed = |key| schema.dead_letters(&pool, ORDERS, DeadLetterFilter { key, limit: NonZero::<u16>::MIN, .. });
    assert_matches!(failed(Some("order-8".to_owned())).await?.as_slice(), []);
    let letters = failed(order.key.clone()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected the failed order, got {letters:?}"))?;
    assert_eq!((letter.id, &letter.key, letter.cause, letter.failure.as_deref()), (id, &order.key, DeadLetterCause::Failed, Some(reason)));
    assert_eq!(schema.replay(&pool, ORDERS, letter.id, letter.finished).await?, Replay::Queued, "the job can reclaim its own retained key");
    let replay = process(Outcome::Completed).await?;
    let amounts = sqlx::query_scalar::<_, i32>("SELECT amount FROM charge ORDER BY amount").fetch_all(&pool).await?;
    assert_eq!([first, replay], [[2, 5, 11]; 2]);
    assert_eq!(amounts, first);
    assert_matches!(schema.status(&pool, ORDERS, id).await?, Some(JobStatus::Completed { .. }));
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_handler_whose_job_was_taken_over_commits_none_of_its_rows() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "taken", &[local(ORDERS)]).await?;
    sqlx::raw_sql("CREATE TABLE charge (attempt int)").execute(&pool).await?;
    Schema::default().send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let (former, latter) = (jobs.queue(ORDERS.to_owned(), WorkerConfig::default()), jobs.queue(ORDERS.to_owned(), impatient()));
    let (stop, refusal) = (CancellationToken::new(), RefCell::new(None));
    let run = former.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
        let charged = delivery.complete_in_transaction(async |connection| {
            sqlx::query("INSERT INTO charge VALUES (1)").execute(connection).await?;
            sqlx::query("UPDATE jobs.job SET visible_at = jobs.now()").execute(&pool).await?;
            let taken = work(&latter).await.map_err(|failure| sqlx::Error::Protocol(failure.to_string()))?;
            latter.complete(taken.lease.completion(Outcome::Completed)).await.map_err(|failure| sqlx::Error::Protocol(failure.to_string()))
        });
        refusal.replace(charged.await.err());
        stop.cancel();
        Outcome::Completed
    });
    run.await?;
    let refusal = refusal.into_inner();
    assert!(matches!(&refusal, Some(StepError::Worker(JobsError::Store { .. }))), "{refusal:?} for a job another worker finished");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM charge").fetch_one(&pool).await?, 0, "charges of the former holder");
    Ok(server.dropped(&pool).await?)
}

// --- [LOCKS]

#[tokio::test]
async fn a_row_held_past_its_lease_delays_its_own_settlement_alone() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "held", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    for number in 0..3 {
        Schema::default().send(&pool, ORDERS, &NewJob::new(&number)?).await?;
    }
    let (holder, rival) = (jobs.queue(ORDERS.to_owned(), impatient()), jobs.queue(ORDERS.to_owned(), impatient()));
    let [locked, sibling, renewed] = [work(&holder).await?, work(&holder).await?, work(&holder).await?];
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(locked.lease.id).execute(&mut *transaction).await?;
    let mut completing = pin!(holder.complete(locked.lease.completion(Outcome::Completed)));
    let working = async {
        holder.complete(sibling.lease.completion(Outcome::Completed)).await?;
        until(&pool, format!("(SELECT visible_at + interval '1 s' < jobs.now() FROM jobs.job WHERE id = '{}')", locked.lease.id)).await?;
        let stolen = timeout(Duration::from_millis(500), rival.poll(1)).await;
        assert!(stolen.is_err(), "{stolen:?} went to a rival while its holder lives");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        early = &mut completing => return Err(format!("{early:?} while another transaction held the row").into()),
        worked = working => worked?,
    }
    rival.close().await?;
    transaction.rollback().await?;
    completing.await?;
    holder.complete(renewed.lease.completion(Outcome::Completed)).await?;
    let ended = sqlx::query_as::<_, (String, i32)>("SELECT outcome::text, attempt FROM jobs.job").fetch_all(&pool).await?;
    assert_eq!(ended, [("done".to_owned(), 1), ("done".to_owned(), 1), ("done".to_owned(), 1)], "each job ends in its first attempt");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_row_locked_for_a_moment_is_settled_before_the_next_poll() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "moment", &[local(ORDERS)]).await?;
    Schema::default().send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() });
    let held = work(&worker).await?;
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(held.lease.id).execute(&mut *transaction).await?;
    let releasing = async {
        sleep(Duration::from_millis(100)).await;
        transaction.rollback().await
    };
    let (completed, released) = timeout(Duration::from_secs(4), async { tokio::join!(worker.complete(held.lease.completion(Outcome::Completed)), releasing) }).await?;
    released?;
    completed?;
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[tokio::test]
async fn a_wait_past_its_deadline_is_decided_by_the_signal_that_was_open_then(#[values(true, false)] commits: bool) -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "signal", &[local(ORDERS)]).await?;
    let schema = Schema::default();
    schema.send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    let mut paying = pool.begin().await?;
    schema.signal(&mut *paying, ORDERS, "paid", &"in full").await?;
    let waited = async || Ok::<_, Box<dyn Error>>(worker.wait(&work(&worker).await?.lease, "paid", seconds(1)).await?);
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
    Ok(server.dropped(&pool).await?)
}

// --- [WAKING]

#[tokio::test]
async fn a_listening_worker_wakes_for_each_send_and_each_due_time_without_polling() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "wakes", &[local(ORDERS)]).await?;
    let config = WorkerConfig { poll_interval: seconds(3_600), ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).with_notifications(PgConnectOptions::clone(&pool.connect_options())).queue(ORDERS.to_owned(), config);
    for (number, delay) in [None, None, PositiveDuration::new(Duration::from_secs(1)), None].into_iter().enumerate() {
        let sending = async { Schema::default().send(&pool, ORDERS, &NewJob { delay, ..NewJob::new(&number)? }).await.map_err(Box::<dyn Error>::from) };
        let (handed, sent) = tokio::join!(work(&worker), sending);
        let handed = handed?;
        assert_eq!(handed.lease.id, sent?, "the job handed over for send {number}");
        worker.complete(handed.lease.completion(Outcome::Completed)).await?;
    }
    Ok(server.dropped(&pool).await?)
}

async fn falling_silent(port: u16, silent: CancellationToken) -> io::Result<u16> {
    let entrance = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let published = entrance.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = entrance.accept().await {
            let lost = if silent.is_cancelled() { CancellationToken::new() } else { silent.clone() };
            tokio::spawn(async move {
                let mut upstream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
                match lost.run_until_cancelled(copy_bidirectional(&mut client, &mut upstream)).await {
                    Some(copied) => copied,
                    None => pending().await,
                }
            });
        }
    });
    Ok(published)
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let (pool, silent) = (installed(&server, "silent", &[local(ORDERS)]).await?, CancellationToken::new());
    let through = reached(&pool, falling_silent(server.port.get(), silent.clone()).await?);
    let working = PgPoolOptions::new().max_connections(1).connect_lazy_with(through.clone());
    let worker = Postgres::new(working, Schema::default()).with_notifications(through).queue(ORDERS.to_owned(), WorkerConfig { lease: seconds(4), ..WorkerConfig::default() });
    let mut receiving = pin!(worker.poll(1));
    tokio::select! {
        early = &mut receiving => return Err(format!("{early:?} from an empty queue").into()),
        listening = until(&pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'LISTEN%')") => listening?,
    }
    tokio::select! {
        early = &mut receiving => return Err(format!("{early:?} from an empty queue").into()),
        () = sleep(Duration::from_secs(1)) => silent.cancel(),
    }
    let sent = Schema::default().send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    let received = timeout(Duration::from_secs(40), receiving).await??;
    assert!(matches!(&received, WorkerEvent::Work(envelope) if envelope.lease.id == sent), "{received:?} in place of {sent}");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_worker_told_to_stop_ends_within_its_grace_period_though_its_database_never_answers() -> Result<(), Box<dyn Error>> {
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(silent.local_addr()?.port());
    let config = WorkerConfig { grace_period: seconds(1), ..WorkerConfig::default() };
    let worker = Postgres::new(PgPoolOptions::new().connect_lazy_with(options), Schema::default()).queue(ORDERS.to_owned(), config);
    let running = worker.run(NonZero::<u16>::MIN, sleep(Duration::from_millis(200)), async |_| Outcome::Completed);
    Ok(timeout(Duration::from_secs(3), running).await??)
}

// --- [SCHEDULES]

#[tokio::test]
async fn replicas_in_postgresql_send_missed_times_once() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "schedule", &[local(ORDERS)]).await?;
    let store = Held { pool: pool.clone(), jobs: Postgres::new(pool.clone(), Schema::default()), name: ORDERS.to_owned() };
    replicas_send_missed_times_once(&store, MissedTimes::All).await?;
    Ok(server.dropped(&pool).await?)
}
