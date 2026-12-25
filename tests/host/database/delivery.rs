use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use futures::future::join_all;
use rstest::rstest;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{Cron, JobsError, Lease, MissedTimes, NewJob, Outcome, PositiveDuration, Postgres, RetryPolicy, Schedule, StepError, Worker, WorkerConfig, WorkerEvent};
use zirbana_jobs_tests::work;

use super::queue::{installed, local};
use super::server::until;
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const ORDERS: &str = "orders";
pub(super) const CONTENDED: &str = "EXISTS (SELECT FROM pg_locks l JOIN pg_database d ON d.oid = l.database WHERE d.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted)";
const LEDGER: &str = "CREATE TABLE reserved (id bigint PRIMARY KEY GENERATED ALWAYS AS IDENTITY, job uuid, made_at timestamptz DEFAULT clock_timestamp());
    CREATE TABLE charged (job uuid, attempt bigint, receipt bigint REFERENCES reserved DEFERRABLE INITIALLY DEFERRED,
        noticed_after int DEFAULT current_setting('tcp_keepalives_idle')::int + current_setting('tcp_keepalives_interval')::int * current_setting('tcp_keepalives_count')::int)";
const AGAIN: Outcome = Outcome::Retry { delay: None };

// --- [FIXTURES] ------------------------------------------------------------------------

fn seconds(count: u64) -> PositiveDuration { PositiveDuration::new(Duration::from_secs(count)).unwrap_or(PositiveDuration::MAX) }

fn impatient() -> WorkerConfig {
    let moment = const { PositiveDuration::new(Duration::from_millis(20)).unwrap() };
    WorkerConfig { lease: seconds(4), poll_interval: moment, retry: RetryPolicy { attempts: NonZero::<u32>::MAX, initial: moment, cap: moment, ..RetryPolicy::default() }, ..WorkerConfig::default() }
}

async fn opened(purpose: &str) -> Result<(Shared, PgPool), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, purpose, &[local(ORDERS)]).await?;
    sqlx::raw_sql(LEDGER).execute(&pool).await?;
    Ok((server, pool))
}

pub(super) fn reached(pool: &PgPool, port: u16) -> PgConnectOptions { PgConnectOptions::clone(&pool.connect_options()).port(port) }

pub(super) async fn send(pool: &PgPool, queue: &str, payload: &str) -> Result<String, Box<dyn Error>> { Ok(Schema::default().send(pool, queue, &NewJob::new(&payload)?).await?) }

pub(super) async fn listening(pool: &PgPool, port: u16, queue: &str, config: WorkerConfig) -> Result<Worker, Box<dyn Error>> {
    let direct = reached(pool, port).application_name("listening");
    let worker = Postgres::new(PgPoolOptions::new().connect_lazy_with(direct.clone()), Schema::default()).with_notifications(direct).queue(queue.to_owned(), config);
    until(pool, "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND application_name = 'listening' AND query LIKE 'LISTEN%')").await?;
    Ok(worker)
}

pub(super) async fn woken<T>(worker: &Worker, pool: &PgPool, event: impl AsyncFnOnce() -> Result<T, Box<dyn Error>>) -> Result<Lease, Box<dyn Error>> {
    let since = sqlx::query_scalar::<_, String>("SELECT clock_timestamp()::text").fetch_one(pool).await?;
    let asleep = format!(
        "coalesce((SELECT state = 'idle' AND query ~ 'jobs[.](next_visible|maintain)' FROM pg_stat_activity WHERE datname = current_database() AND application_name = 'listening'
             AND query_start > '{since}' AND query ~ 'jobs[.]' AND query !~ 'jobs[.]channel' ORDER BY query_start DESC LIMIT 1), false)"
    );
    let mut receiving = pin!(timeout(Duration::from_mins(2), worker.poll(1)));
    tokio::select! {
        early = &mut receiving => return Err(format!("{early:?} before anything freed a job").into()),
        sleeping = until(pool, asleep) => sleeping?,
    }
    drop(event().await?);
    let Ok(received) = receiving.await else {
        let jobs = sqlx::query_scalar::<_, String>("SELECT coalesce(jsonb_agg(to_jsonb(j)), '[]')::text FROM jobs.job j").fetch_one(pool).await?;
        return Err(format!("nothing woke the worker for {jobs}").into());
    };
    let WorkerEvent::Work(envelope) = received? else { return Err("the worker ended in place of a job".into()) };
    Ok(envelope.lease)
}

async fn charged(pool: &PgPool, port: u16, queue: &str) -> Result<Vec<(String, i32)>, Box<dyn Error>> {
    let handlers = PgPoolOptions::new().max_connections(1).connect_lazy_with(reached(pool, port).options([("idle_in_transaction_session_timeout", "500ms"), ("transaction_timeout", "1s")]));
    let worker = Postgres::new(handlers, Schema::default()).queue(queue.to_owned(), impatient());
    let finished = until(pool, format!("NOT EXISTS (SELECT FROM jobs.job WHERE queue = '{queue}' AND finished_at IS NULL)"));
    let misreported = RefCell::new(Vec::new());
    let run = worker.run(const { NonZero::new(4).unwrap() }, async { drop(finished.await) }, async |delivery| {
        let (lease, kind) = (&delivery.envelope().lease, delivery.envelope().decode::<&str>().unwrap_or_default());
        let attempt = NonZero::<i64>::from(lease.attempt).get();
        let reserving = delivery
            .step_in_transaction("reserve", async |connection| sqlx::query_scalar::<_, i64>("INSERT INTO reserved (job) VALUES ($1::uuid) RETURNING id").bind(&lease.id).fetch_one(connection).await);
        let reserved = if (kind, attempt) == ("forgets", 2) { Ok(0) } else { reserving.await };
        let Ok(receipt) = reserved else { return AGAIN };
        let charging = delivery.complete_in_transaction(async |connection| {
            let billed = if (kind, attempt) == ("fails", 2) { 0 } else { receipt };
            sqlx::query("INSERT INTO charged VALUES ($1::uuid, $2, $3)").bind(&lease.id).bind(attempt).bind(billed).execute(connection).await?;
            let lapsed = format!("(SELECT clock_timestamp() > made_at + interval '5 s' FROM reserved WHERE id = {receipt})");
            match (kind, attempt) {
                ("fails" | "forgets", 1) => Err(sqlx::Error::RowNotFound),
                ("outlasts", _) => until(pool, lapsed).await.map_err(|late| sqlx::Error::Protocol(late.to_string())),
                _ => Ok(()),
            }
        });
        let Err(failure) = charging.await else { return Outcome::Completed };
        let committed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM charged WHERE job = $1::uuid AND attempt = $2)").bind(&lease.id).bind(attempt).fetch_one(pool).await;
        let is_reported = committed.is_ok_and(|is_committed| is_committed == matches!(failure, StepError::Worker(JobsError::CommitUnknown { .. })));
        (!is_reported).then(|| misreported.borrow_mut().push(failure));
        AGAIN
    });
    run.await?;
    assert!(misreported.borrow().is_empty(), "a commit whose answer was lost, and no other failure, is unknown: {misreported:?}");
    let entries = "SELECT concat_ws(' ', j.message #>> '{}', j.outcome, (SELECT count(*) FROM reserved r WHERE r.job = j.id),
                       (SELECT count(*) FROM charged c JOIN reserved r ON (r.id, r.job) = (c.receipt, c.job) WHERE c.job = j.id)), j.attempt FROM jobs.job j WHERE j.queue = $1 ORDER BY 1";
    Ok(sqlx::query_as(entries).bind(queue).fetch_all(pool).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSACTIONS]

#[rstest]
#[tokio::test]
async fn a_handlers_rows_and_its_completion_commit_once_whichever_answer_is_lost(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("charges").await?;
    let swept = sweep(fault, 12, async |line| {
        let queue = unique(ORDERS);
        Schema::default().define(&pool, &local(&queue)).await?;
        send(&pool, &queue, "plain").await?;
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), line).await?;
        let ended = line.until_killed(charged(&pool, port, &queue)).await.transpose()?;
        let booked = if let Some(ended) = ended { ended } else { charged(&pool, server.port.get(), &queue).await? };
        assert!(matches!(booked.as_slice(), [(entry, _)] if entry == "plain done 1 1"), "{booked:?} where one reservation and one charge are due, {line}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn every_finished_job_has_its_rows_once_beside_failing_effects_and_rival_workers() -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("rivals").await?;
    for kind in ["fails", "forgets", "outlasts", "plain"] {
        send(&pool, ORDERS, kind).await?;
    }
    let (booked, same) = tokio::join!(charged(&pool, server.port.get(), ORDERS), charged(&pool, server.port.get(), ORDERS));
    let expected = [("fails done 1 1", 3), ("forgets diverged 1 0", 2), ("outlasts done 1 1", 1), ("plain done 1 1", 1)].map(|(entry, attempts)| (entry.to_owned(), attempts));
    assert_eq!([booked?, same?], [expected.to_vec(), expected.to_vec()], "the end, reservations, charges and attempts of each job");
    let noticed = sqlx::query_scalar::<_, i32>("SELECT max(noticed_after) FROM charged").fetch_one(&pool).await?;
    assert!((1..=30).contains(&noticed), "PostgreSQL notices after {noticed} s that a handler's machine is gone");
    Ok(server.dropped(&pool).await?)
}

// --- [LEASES_AND_WAITS]

#[tokio::test]
async fn the_only_attempt_of_a_job_reaches_a_handler_whichever_answer_is_lost() -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("only").await?;
    let swept = sweep(Fault::Unanswered, 8, async |line| {
        let queue = unique(ORDERS);
        Schema::default().define(&pool, &local(&queue)).await?;
        send(&pool, &queue, "once").await?;
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", server.port), line).await?;
        let config = WorkerConfig { retry: RetryPolicy { attempts: NonZero::<u32>::MIN, ..RetryPolicy::default() }, ..impatient() };
        let worker = Postgres::new(PgPoolOptions::new().connect_lazy_with(reached(&pool, port)), Schema::default()).queue(queue, config);
        worker.complete(work(&worker).await?.lease.completion(Outcome::Completed)).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_job_its_caller_is_still_completing_stays_with_its_worker_and_delays_no_other() -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("held").await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let [holder, rival] = [(); 2].map(|()| jobs.queue(ORDERS.to_owned(), impatient()));
    send(&pool, ORDERS, "held").await?;
    send(&pool, ORDERS, "sibling").await?;
    let (held, sibling) = (work(&holder).await?.lease, work(&holder).await?.lease);
    let mut open = pool.begin().await?;
    assert!(Schema::default().complete(&mut *open, &held).await?, "the caller completes the job in its own transaction");
    until(&pool, format!("(SELECT visible_at + interval '1 s' < jobs.now() FROM jobs.job WHERE id = '{}')", held.id)).await?;
    let free = send(&pool, ORDERS, "free").await?;
    assert_eq!(work(&rival).await?.lease.id, free, "the holder keeps both of its jobs past their first lease");
    let mut completing = pin!(holder.complete(held.completion(Outcome::Completed)));
    tokio::select! {
        early = &mut completing => return Err(format!("{early:?} while another transaction held the row").into()),
        settled = holder.complete(sibling.completion(Outcome::Completed)) => settled?,
    }
    open.rollback().await?;
    completing.await?;
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::committed("COMMIT", r#"{"signal":"in full"}"#)]
#[case::rolled_back("ROLLBACK", r#""timeout""#)]
#[tokio::test]
async fn a_wait_past_its_deadline_is_decided_by_the_signal_that_was_open_then(#[case] ending: &'static str, #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("signal").await?;
    send(&pool, ORDERS, "unpaid").await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    let mut paying = pool.acquire().await?;
    sqlx::raw_sql("BEGIN").execute(&mut *paying).await?;
    Schema::default().signal(&mut *paying, ORDERS, "paid", &"in full").await?;
    let waited = async || Ok::<_, Box<dyn Error>>(serde_json::to_string(&worker.wait(&work(&worker).await?.lease, "paid", seconds(1)).await?)?);
    let open = waited().await?;
    until(&pool, "(SELECT deadline < jobs.now() FROM jobs.workflow_step)").await?;
    let undecided = waited().await?;
    sqlx::raw_sql(ending).execute(&mut *paying).await?;
    assert_eq!([open, undecided, waited().await?], ["null", "null", expected], "the wait before its deadline, after it, and after {ending}");
    Ok(server.dropped(&pool).await?)
}

// --- [WAKING_AND_SCHEDULES]

#[tokio::test]
async fn a_listening_worker_sleeps_until_something_frees_a_job() -> Result<(), Box<dyn Error>> {
    let ((server, pool), schema) = (opened("wakes").await?, Schema::default());
    let worker = listening(&pool, server.port.get(), ORDERS, WorkerConfig { lease: seconds(3_600), poll_interval: seconds(3_600), ..WorkerConfig::default() }).await?;
    let mut open = pool.begin().await?;
    schema.send(&mut *open, ORDERS, &NewJob::new(&"committed after maintenance")?).await?;
    let sent = woken(&worker, &pool, async || Ok((schema.maintain(&pool).await?, schema.maintain(&pool).await?, schema.maintain(&pool).await?, open.commit().await?))).await?;
    worker.complete(sent.completion(Outcome::Failed)).await?;
    let replayed = woken(&worker, &pool, async || Ok(schema.replay(&pool, &sent.id).await?)).await?;
    let mut waiting = pool.begin().await?;
    let wait = sqlx::query("SELECT jobs.record_step($1::uuid, $2::uuid, 'wait', 'paid', delay => '1 hour')").bind(&replayed.id).bind(&replayed.delivery);
    wait.execute(&mut *waiting).await?;
    let suspending = async {
        until(&pool, CONTENDED).await?;
        Ok::<_, Box<dyn Error>>(waiting.commit().await?)
    };
    let racing = async || {
        let (signalled, suspended) = tokio::join!(schema.signal(&pool, ORDERS, "paid", &1), suspending);
        Ok::<_, Box<dyn Error>>((signalled?, suspended?))
    };
    let paid = woken(&worker, &pool, racing).await?;
    worker.complete(paid.completion(Outcome::Retry { delay: Some(seconds(1)) })).await?;
    worker.complete(work(&worker).await?.lease.completion(Outcome::Failed)).await?;
    schema.pause(&pool, ORDERS, true).await?;
    send(&pool, ORDERS, "paused").await?;
    let resumed = woken(&worker, &pool, async || Ok(schema.pause(&pool, ORDERS, false).await?)).await?;
    worker.complete(resumed.completion(Outcome::Completed)).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let [patient, doomed] = [WorkerConfig { lease: seconds(3_600), ..impatient() }, impatient()].map(|config| jobs.queue(ORDERS.to_owned(), config));
    send(&pool, ORDERS, "returned").await?;
    let held = work(&patient).await?.lease;
    let returned = woken(&worker, &pool, async || Ok(patient.complete(held.completion(AGAIN)).await?)).await?;
    worker.complete(returned.completion(Outcome::Completed)).await?;
    let abandoned = send(&pool, ORDERS, "abandoned").await?;
    drop((work(&doomed).await?, doomed));
    assert_eq!(work(&worker).await?.lease.id, abandoned, "the job of a worker that died");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_worker_whose_connections_fall_silent_takes_the_next_job_over_new_ones() -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("silent").await?;
    let entrance = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let (through, direct, silent) = (entrance.local_addr()?.port(), server.port.get(), CancellationToken::new());
    let silenced = silent.clone();
    let _proxy = AbortOnDropHandle::new(tokio::spawn(async move {
        while let (Ok((mut client, _)), Ok(mut upstream)) = (entrance.accept().await, TcpStream::connect((Ipv4Addr::LOCALHOST, direct)).await) {
            let lost = if silenced.is_cancelled() { CancellationToken::new() } else { silenced.clone() };
            tokio::spawn(async move {
                drop(lost.run_until_cancelled(copy_bidirectional(&mut client, &mut upstream)).await);
                pending::<()>().await;
            });
        }
    }));
    let worker = listening(&pool, through, ORDERS, WorkerConfig { lease: seconds(4), ..WorkerConfig::default() }).await?;
    woken(&worker, &pool, async || Ok((silent.cancel(), send(&pool, ORDERS, "unheard").await?))).await?;
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn replicas_send_each_missed_time_once() -> Result<(), Box<dyn Error>> {
    let (server, pool) = opened("schedule").await?;
    sqlx::query("INSERT INTO jobs.schedule VALUES ('orders', 'digest', date_trunc('month', jobs.now(), 'UTC') - interval '3 months')").execute(&pool).await?;
    let schedule = Schedule { missed: MissedTimes::All, name: "digest".to_owned(), ..Schedule::from("0 0 1 * *".parse::<Cron>()?) };
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let replicas = [(); 4].map(|()| jobs.queue(ORDERS.to_owned(), WorkerConfig { schedule: Some(schedule.clone()), ..WorkerConfig::default() }));
    until(&pool, "(SELECT last_scheduled_at = date_trunc('month', jobs.now(), 'UTC') FROM jobs.schedule)").await?;
    join_all(replicas.map(Worker::close)).await.into_iter().collect::<Result<(), _>>()?;
    let sent = sqlx::query_scalar::<_, i32>("SELECT extract(month FROM age(date_trunc('month', jobs.now(), 'UTC'), (message #>> '{}')::timestamptz))::int FROM jobs.job ORDER BY 1 DESC");
    assert_eq!(sent.fetch_all(&pool).await?, [2, 1, 0], "how many months ago each time sent was due");
    Ok(server.dropped(&pool).await?)
}
