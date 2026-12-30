use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use rstest::rstest;
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, types::Json};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Contents, QueueDefinition, QueueLocation, Schema, StreamStorage};
use zirbana_jobs::postgres::{Backlog, Cursor, DeadLetterEvent, StreamPage};
use zirbana_jobs::{
    DeadLetterCause, DeadLetterFilter, ErrorCode, GroupChange, InitialPosition, JobStatus, JobsError, NewJob, Occurrence, Outcome, Pause, PositiveDuration, Postgres, Replay, RetryPolicy, Schedule,
    WorkerConfig, WorkerOrigin,
};
use zirbana_jobs_tests::postgres::{installed, local, remote, stream};
use zirbana_jobs_tests::versions::runs_stay_with_their_version_while_one_of_its_workers_lives;
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, SharedServer, sqlstate, until};

use super::queue::Held;

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";

fn purposes(name: &str) -> [QueueDefinition; 4] {
    let moved = QueueDefinition { location: QueueLocation::Remote { destination: Some("main/spare".to_owned()), receiver: None, is_stream: false }, ..local(name) };
    [local(name), stream(name, StreamStorage::default()), remote(name), moved]
}

fn code<T>(answer: Result<T, JobsError>) -> Option<ErrorCode> { answer.err().and_then(|refusal| refusal.code()) }

async fn leased(pool: &PgPool, queue: &str, worker: Option<(&str, &WorkerOrigin)>) -> Result<Option<Uuid>, sqlx::Error> {
    let lease = sqlx::query_scalar("SELECT id FROM jobs.lease($1, ARRAY[uuidv7()], 5, '1 min', $2, process => $3, release => $4)").bind(queue).bind(worker.map(|(version, _)| version));
    lease.bind(worker.map(|(_, origin)| origin.process.as_str())).bind(worker.map(|(_, origin)| origin.release.as_str())).fetch_optional(pool).await
}

async fn aged(pool: &PgPool, records: &str) -> Result<(), sqlx::Error> {
    let aging = format!(
        "UPDATE jobs.stream_record SET sent_at = sent_at - interval '1 year' WHERE {records};
         UPDATE jobs.stream_partition p SET newest_sent_at = (
             SELECT max(r.sent_at) FROM jobs.stream_record r WHERE r.stream = p.stream AND r.position >= p.first_position AND r.position < p.end_position)"
    );
    sqlx::raw_sql(AssertSqlSafe(aging)).execute(pool).await.map(drop)
}

async fn maintained(pool: &PgPool) -> Result<(), Box<dyn Error>> { until(pool, "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'").await }

async fn defined(pool: &PgPool, name: &str) -> Result<Option<QueueDefinition>, JobsError> { Ok(Schema::default().queue(name).find(pool).await?.map(|queue| queue.definition())) }

async fn pid(connection: &mut PgConnection) -> Result<i32, sqlx::Error> { sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(connection).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PURPOSE]

#[rstest]
#[case::a_queue_becomes_a_stream(0, 1, true, Some(ErrorCode::WrongQueueKind))]
#[case::a_stream_becomes_a_queue(1, 0, true, Some(ErrorCode::WrongQueueKind))]
#[case::a_sender_that_met_nobody_turns_elsewhere(2, 3, true, None)]
#[case::a_send_that_rolls_back(0, 1, false, None)]
#[tokio::test]
async fn a_queue_changes_its_purpose_once_no_open_send_remains_and_none_it_would_lose(
    #[case] from: usize,
    #[case] to: usize,
    #[case] commits: bool,
    #[case] refusal: Option<ErrorCode>,
) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "purpose", &[]).await?;
    let [held, wanted] = [from, to].map(|purpose| purposes(ORDERS).into_iter().nth(purpose).unwrap_or_else(|| local(ORDERS)));
    schema.define(&pool, &held).await?;
    let (mut sending, mut changing) = (pool.acquire().await?, pool.acquire().await?);
    let (sender, changer) = (pid(&mut sending).await?, pid(&mut changing).await?);
    let mut open = sending.begin().await?;
    schema.queue(ORDERS).typed().send(&mut *open, &NewJob::new(&1)?).await?;
    let answer = {
        let mut change = pin!(schema.define(&mut *changing, &wanted));
        tokio::select! {
            early = &mut change => return Err(format!("{early:?} while a send was open").into()),
            waiting = until(&pool, format!("{sender} = ANY(pg_blocking_pids({changer}))")) => waiting?,
        }
        if commits {
            open.commit().await?
        } else {
            open.rollback().await?
        }
        change.await
    };
    assert_eq!(code(answer), refusal, "{held:?} to {wanted:?}");
    assert_eq!(defined(&pool, ORDERS).await?, Some(refusal.map_or(wanted, |_| held)), "the definition afterwards");
    Ok(server.drop_database(&pool).await?)
}

#[derive(Debug, Clone, Copy)]
enum Remains {
    DeadLetter,
    Signal,
    Schedule,
    Receipt,
}

#[rstest]
#[case::a_dead_letter(Remains::DeadLetter, false)]
#[case::a_signal(Remains::Signal, false)]
#[case::the_receipt_of_a_relayed_message(Remains::Receipt, false)]
#[case::the_position_of_a_schedule(Remains::Schedule, true)]
#[tokio::test]
async fn what_a_queue_still_holds_keeps_its_purpose_and_a_retired_schedule_does_not(#[case] remains: Remains, #[case] is_released_by_retirement: bool) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "remains", &[local(ORDERS)]).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    match remains {
        Remains::DeadLetter => {
            schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
            work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        }
        Remains::Signal => _ = schema.queue(ORDERS).signal(&pool, "paid", &1).await?,
        Remains::Schedule => {
            let schedules = vec![Schedule::from("0 3 * * *".parse::<zirbana_jobs::Cron>()?)];
            let scheduled = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig { schedules, ..WorkerConfig::default() });
            work(&scheduled).await?.complete(Outcome::Completed).await?;
            sqlx::query("DELETE FROM jobs.job").execute(&pool).await?;
        }
        Remains::Receipt => {
            sqlx::query("INSERT INTO jobs.inbox (id, origin, queue, outbox_position, digest) VALUES (uuidv7(), uuidv7(), $1, 1, '')").bind(ORDERS).execute(&pool).await?;
        }
    }
    assert_eq!(code(schema.define(&pool, &remote(ORDERS)).await), Some(ErrorCode::WrongQueueKind), "while {remains:?} remains");
    assert!(schema.queue(ORDERS).retire(&pool).await?, "retiring the queue");
    assert_eq!(code(schema.define(&pool, &remote(ORDERS)).await).is_none(), is_released_by_retirement, "after retirement with {remains:?}");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_retired_queue_refuses_sends_and_schedules_drains_what_it_took_and_reopens_where_it_was() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "retired", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let scheduled = || Ok::<_, Box<dyn Error>>(jobs.queue(ORDERS.to_owned(), WorkerConfig { schedules: vec!["0 3 * * *".parse::<zirbana_jobs::Cron>()?.into()], ..WorkerConfig::default() }));
    let holds_work = async || Ok::<_, JobsError>(schema.queues(&pool).await?.values().any(|queue| queue.holds(Contents::Work)));
    let opening = scheduled()?;
    let due = work(&opening).await?;
    let waiting = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    assert!(schema.queue(ORDERS).retire(&pool).await?, "retiring the queue");
    assert_eq!(code(schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&2)?).await), Some(ErrorCode::QueueRetired), "a send after retirement");
    sqlx::query("UPDATE jobs.schedule SET last_scheduled_at = last_scheduled_at - interval '1 day'").execute(&pool).await?;
    assert!(holds_work().await?, "a leased and a waiting job remain");
    due.complete(Outcome::Completed).await?;
    opening.close().await?;
    let draining = scheduled()?;
    until(&pool, "(SELECT last_scheduled_at > now() - interval '1 day' FROM jobs.schedule)").await?;
    let last = work(&draining).await?;
    assert_eq!(last.envelope().lease.id, waiting, "the job taken before retirement");
    last.complete(Outcome::Completed).await?;
    assert!(!holds_work().await?, "the time that passed while retired sent a job");
    schema.define(&pool, &local(ORDERS)).await?;
    let marker = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&3)?).await?;
    let reopened = scheduled()?;
    assert_eq!(work(&reopened).await?.envelope().lease.id, marker, "the schedule goes on from its last time");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_paused_queue_accepts_sends_and_hands_them_over_when_it_resumes() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "paused", &[local(ORDERS)]).await?;
    let orders = schema.queue(ORDERS);
    assert_eq!([orders.pause(&pool, true).await?, orders.pause(&pool, true).await?], [true, false], "pausing twice");
    let sent = orders.typed().send(&pool, &NewJob::new(&1)?).await?;
    assert_eq!(leased(&pool, ORDERS, None).await?, None, "what a paused queue hands over");
    assert!(orders.pause(&pool, false).await?, "resuming");
    assert_eq!(code(schema.queue("unknown").pause(&pool, false).await), Some(ErrorCode::UnknownQueue), "resuming a queue this database lacks");
    assert_eq!(leased(&pool, ORDERS, None).await?, Some(sent));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_pause_waits_for_the_lease_under_way_and_none_follows_it() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "pausing", &[local(ORDERS)]).await?;
    let orders = schema.queue(ORDERS);
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, core::iter::repeat_n((ORDERS, &job), 2)).await?;
    let mut leasing = pool.begin().await?;
    let leaser = pid(&mut leasing).await?;
    let taken = sqlx::query("SELECT FROM jobs.lease($1, ARRAY[uuidv7()], 5, '1 min', NULL)").bind(ORDERS).fetch_all(&mut *leasing).await?;
    assert_eq!(taken.len(), 1, "the lease that is under way");
    {
        let mut pausing = pin!(orders.pause(&pool, true));
        tokio::select! {
            early = &mut pausing => return Err(format!("{early:?} while a lease was under way").into()),
            waiting = until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {leaser} = ANY(pg_blocking_pids(pid)))")) => waiting?,
        }
        assert_eq!(leased(&pool, ORDERS, None).await?, None, "a lease beside the pause that waits");
        leasing.commit().await?;
        assert!(pausing.await?, "pausing")
    };
    assert_eq!(leased(&pool, ORDERS, None).await?, None, "a lease after the pause");
    Ok(server.drop_database(&pool).await?)
}

// --- [VERSIONS]

#[tokio::test]
async fn a_started_workflow_stays_with_its_version_until_it_is_routed_to_another() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "versions", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let worker = |version: &str| jobs.queue(ORDERS.to_owned(), WorkerConfig { version: Some(version.to_owned()), ..WorkerConfig::default() });
    let (first, second) = (worker("v1"), worker("v2"));
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&"finished")?).await?;
    work(&first).await?.complete(Outcome::Completed).await?;
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&"started")?).await?;
    let mut started = work(&second).await?;
    let id = started.envelope().lease.id;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await?;
    started.complete(Outcome::Retry { delay: Some(Duration::from_millis(1)), reason: None }).await?;
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&"fresh")?).await?;
    let route = || schema.queue(ORDERS).route_to_version(&pool, "v1");
    assert_eq!([route().await?, route().await?], [1, 0], "only the started workflow changes version, once");
    assert_eq!(work(&first).await?.envelope().lease.id, id, "the run after it was routed to v1");
    assert_eq!(work(&second).await?.envelope().decode::<&str>()?, "fresh", "a new job beside it");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn started_runs_in_postgresql_stay_with_their_version_and_new_jobs_go_to_any_worker() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "draining", &[local(ORDERS)]).await?;
    runs_stay_with_their_version_while_one_of_its_workers_lives(&Held { pool: pool.clone(), jobs: Postgres::new(pool.clone(), Schema::default()), name: ORDERS.to_owned() }).await?;
    Ok(server.drop_database(&pool).await?)
}

// --- [ACCESS]

#[tokio::test]
async fn a_sender_reaches_the_queues_that_admit_it_and_a_worker_everything_but_the_schema_itself() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "access", &[]).await?;
    let database = pool.connect_options().get_database().unwrap_or_default().to_owned();
    let [sender, worker] = ["sender", "worker"].map(|role| format!("{database}_{role}"));
    let admitting = |name: &str, admits: bool| QueueDefinition { senders: admits.then(|| sender.clone()).into_iter().collect(), ..local(name) };
    for queue in [admitting("open", true), admitting("private", false), remote("elsewhere")] {
        schema.define(&pool, &queue).await?;
    }
    for role in [&sender, &worker] {
        server.administer(format!("CREATE ROLE {role} LOGIN PASSWORD '{PASSWORD}'")).await?;
    }
    sqlx::raw_sql("GRANT USAGE ON SCHEMA jobs TO PUBLIC; GRANT ALL ON ALL TABLES IN SCHEMA jobs TO PUBLIC; GRANT EXECUTE ON ALL ROUTINES IN SCHEMA jobs TO PUBLIC").execute(&pool).await?;
    let [produces, works] = [Schema::PRODUCER, Schema::WORKER];
    server.server("tests", &PASSWORD.into()).grant_schema(&mut *pool.acquire().await?, "jobs", &BTreeMap::from([(sender.as_str(), produces), (worker.as_str(), works)])).await?;
    let mut answers = Vec::new();
    for role in [&sender, &worker] {
        let mut connection = PgConnection::connect_with(&PgConnectOptions::clone(&pool.connect_options()).username(role)).await?;
        for statement in [
            "SELECT jobs.send('open', '1')",
            "SELECT jobs.signal('open', 'paid', '1')",
            "SELECT jobs.send('private', '1')",
            "SELECT jobs.signal('private', 'paid', '1')",
            "SELECT jobs.send('elsewhere', '1')",
            "SELECT FROM jobs.lease('open', ARRAY[uuidv7()], 5, '1 min', NULL)",
            "SELECT FROM jobs.job",
            "DROP TABLE jobs.job",
            "CREATE TABLE jobs.mine ()",
        ] {
            answers.push(sqlstate(sqlx::query(AssertSqlSafe(statement)).execute(&mut connection).await)?);
        }
        connection.close().await?;
    }
    let refused = Some("42501".to_owned());
    let expected = [[true, true, false, false, false, false, false, false, false], [true, true, true, true, true, true, true, false, false]];
    assert_eq!(answers, expected.concat().into_iter().map(|is_allowed| if is_allowed { None } else { refused.clone() }).collect::<Vec<_>>(), "nine statements of the sender, then of the worker");
    server.drop_database(&pool).await?;
    Ok(server.administer(format!("DROP ROLE {sender}; DROP ROLE {worker}")).await?)
}

// --- [RETENTION]

#[rstest]
#[case::just_inside("-1 hour", 6)]
#[case::just_past("1 hour", 0)]
#[tokio::test]
async fn finished_work_goes_once_its_window_has_passed_and_unfinished_work_keeps_its_steps_and_signals(#[case] beyond: &str, #[case] kept: i64) -> Result<(), Box<dyn Error>> {
    const FINISHED: &str = "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NOT NULL) + (SELECT count(*) FROM jobs.signal WHERE queue = 'idle')
        + (SELECT count(*) FROM jobs.stream_record) + (SELECT count(*) FROM jobs.outbox)";
    const UNFINISHED: &str =
        "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NULL), (SELECT count(*) FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.finished_at IS NULL),
        (SELECT count(*) FROM jobs.signal WHERE queue = $1)";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let events = stream("events", StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None });
    let pool = installed(&server, "retention", &[local(ORDERS), local("idle"), events, remote("mail")]).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    for (number, outcome) in [Some(Outcome::Completed), Some(Outcome::Failed { reason: None }), None].into_iter().enumerate() {
        schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&number)?).await?;
        let mut delivery = work(&worker).await?;
        delivery.step("charge", async |_| Ok::<_, JobsError>(number)).await?;
        if let Some(outcome) = outcome {
            delivery.complete(outcome).await?;
        }
    }
    for queue in [ORDERS, "idle"] {
        schema.queue(queue).signal(&pool, "paid", &1).await?;
    }
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, ["events", "events", "mail"].into_iter().map(|name| (name, &job))).await?;
    sqlx::query("SELECT jobs.append_records('events')").execute(&pool).await?;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "UPDATE jobs.job SET finished_at = now() - interval '7 days' - interval '{beyond}' WHERE finished_at IS NOT NULL;
         UPDATE jobs.job SET enqueued_at = now() - interval '30 days';
         UPDATE jobs.signal SET sent_at = now() - interval '8 days', expires_at = now() - interval '{beyond}';
         UPDATE jobs.stream_record SET sent_at = now() - interval '7 days' - interval '{beyond}';
         UPDATE jobs.stream_partition SET newest_sent_at = now() - interval '7 days' - interval '{beyond}';
         UPDATE jobs.queue SET retention = '7 days' WHERE name = 'mail';
         UPDATE jobs.outbox SET acknowledged_at = now() - interval '7 days' - interval '{beyond}';"
    )))
    .execute(&pool)
    .await?;
    maintained(&pool).await?;
    let letters = schema.queue(ORDERS).dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure after maintenance, got {letters:?}"))?;
    let earlier: Occurrence = format!("{}/{}", letter.enqueued, letter.id).parse()?;
    let release = |occurrence| schema.queue(ORDERS).release_dead(&pool, occurrence);
    let released = [release(earlier).await?, release(letter.occurrence()).await?, release(letter.occurrence()).await?];
    assert_eq!(released, [false, true, false], "only the observed failure can be released, once");
    maintained(&pool).await?;
    schema.retire_partitions(&mut *pool.acquire().await?).await?;
    assert_eq!(sqlx::query_scalar::<_, i64>(FINISHED).fetch_one(&pool).await?, kept, "a done and a dead job, a signal, two records and a delivered message, {beyond} past their windows");
    assert_eq!(sqlx::query_as::<_, (i64, i64, i64)>(UNFINISHED).bind(ORDERS).fetch_one(&pool).await?, (1, 1, 1), "the unfinished job, its step, and the signal it may still wait for");
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::neither("", 0)]
#[case::the_sender("UPDATE jobs.installation SET recoverable_since = now() - interval '1 year'", 1)]
#[case::the_receiver("UPDATE jobs.queue SET recoverable_since = now() - interval '1 year'", 1)]
#[tokio::test]
async fn a_delivered_message_stays_while_either_database_can_be_restored_from_before_it(#[case] archive: &str, #[case] kept: i64) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "archived", &[remote("mail")]).await?;
    Schema::default().queue("mail").typed().send(&pool, &NewJob::new(&1)?).await?;
    let aging = format!("UPDATE jobs.queue SET retention = '7 days'; UPDATE jobs.outbox SET acknowledged_at = now() - interval '30 days'; {archive}");
    sqlx::raw_sql(AssertSqlSafe(aging)).execute(&pool).await?;
    maintained(&pool).await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.outbox").fetch_one(&pool).await?, kept);
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_dead_letter_scan_pages_across_shared_finish_times_and_releases_only_observed_failures() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "dead_pages", &[local(ORDERS), local("mail")]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let mut expected = Vec::new();
    for queue in [ORDERS, "mail"] {
        let worker = jobs.queue(queue.to_owned(), WorkerConfig::default());
        for number in 0..2 {
            let id = schema.queue(queue).typed().send(&pool, &NewJob::new(&number)?).await?;
            work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
            expected.push((queue, id));
        }
    }
    sqlx::query("UPDATE jobs.job SET finished_at = now()").execute(&pool).await?;
    expected.sort_unstable();
    let released = async |accepted: BTreeSet<Uuid>| {
        let found = RefCell::new(Vec::new());
        let accept = async |events: &[DeadLetterEvent]| {
            found.borrow_mut().extend(events.iter().map(|event| (event.queue.clone(), event.id, event.released_at.is_some())));
            Ok::<_, !>(accepted.clone())
        };
        let Ok(()) = schema.release_dead_letters(&mut *pool.acquire().await?, NonZero::<u16>::MIN, accept).await?;
        Ok::<_, JobsError>(found.into_inner())
    };
    let states = |are_released: [bool; 4]| expected.iter().zip(are_released).map(|((queue, id), is_released)| ((*queue).to_owned(), *id, is_released)).collect::<Vec<_>>();
    assert_eq!(released(expected.iter().skip(1).take(2).map(|(_, id)| *id).collect()).await?, states([false; 4]), "each failure once, over pages of one");
    assert_eq!(released(BTreeSet::new()).await?, states([false, true, true, false]), "only the accepted ones are released");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_dead_letter_scan_keeps_what_it_released_while_an_operator_replays_another_failure() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let schema = Schema::default();
    let pool = installed(&server, "dead_replayed", &[local(ORDERS)]).await?;
    let worker = Postgres::new(pool.clone(), schema.clone()).queue(ORDERS.to_owned(), WorkerConfig::default());
    for number in 0..2 {
        schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&number)?).await?;
        work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
    }
    worker.close().await?;
    let letters = schema.queue(ORDERS).dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    let [first, second] = letters.as_array().ok_or_else(|| format!("expected two failures, got {letters:?}"))?;
    let accept = async |events: &[DeadLetterEvent]| {
        schema.queue(ORDERS).replay(&pool, second.occurrence()).await?;
        Ok::<_, JobsError>(events.iter().map(|event| event.id).collect::<BTreeSet<_>>())
    };
    schema.release_dead_letters(&mut *pool.acquire().await?, NonZero::<u16>::MIN, accept).await??;
    let left = schema.queue(ORDERS).dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    assert_eq!(left.iter().map(|letter| (letter.id, letter.released_at.is_some())).collect::<Vec<_>>(), [(first.id, true)], "failures that remain, and whether they were released");
    server.drop_database(&pool).await?;
    Ok(())
}

#[tokio::test]
async fn a_retained_key_survives_payload_expiry_and_can_be_reused_after_its_window() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "claims", &[local(ORDERS)]).await?;
    let worker = Postgres::new(pool.clone(), schema.clone()).queue(ORDERS.to_owned(), WorkerConfig::default());
    let hold = const { PositiveDuration::new(Duration::from_hours(14 * 24)).unwrap() };
    let job = NewJob::new(&"charge order")?.with_retained_key("order-7".to_owned(), hold);
    let id = schema.queue(ORDERS).typed().send(&pool, &job).await?;
    let delivery = work(&worker).await?;
    delivery.complete(Outcome::Completed).await?;
    let mut aged = pool.begin().await?;
    sqlx::query("UPDATE jobs.job SET finished_at = finished_at - interval '8 days' WHERE id = $1").bind(id).execute(&mut *aged).await?;
    sqlx::query("UPDATE jobs.key_claim SET expires_at = expires_at - interval '8 days' WHERE job = $1").bind(id).execute(&mut *aged).await?;
    aged.commit().await?;
    maintained(&pool).await?;
    let status = schema.queue(ORDERS).status(&pool, id).await?;
    assert_eq!((status, schema.queue(ORDERS).typed().send(&pool, &job).await?), (None, id), "the payload expired and submitting its key returns the old job ID");
    sqlx::query("UPDATE jobs.key_claim SET expires_at = expires_at - interval '7 days' WHERE job = $1").bind(id).execute(&pool).await?;
    let fresh = schema.queue(ORDERS).typed().send(&pool, &job).await?;
    assert_ne!(fresh, id, "a submit after the hold returns a new job ID");
    let returned = work(&worker).await?;
    assert_eq!((returned.envelope().lease.id, returned.envelope().decode::<&str>()?), (fresh, "charge order"), "one new charge is available to a worker");
    returned.complete(Outcome::Completed).await?;
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_stream_past_its_size_drops_its_oldest_records_and_tells_the_reader_how_many() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let stored = |max_bytes| stream("events", StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes });
    let pool = installed(&server, "size", &[stored(None)]).await?;
    for number in 0..25 {
        schema.queue("events").typed().send(&pool, &NewJob::new(&number)?).await?;
    }
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let first = work(&reader).await?;
    until(&pool, "NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    schema.define(&pool, &stored(Some(NonZero::<u64>::MIN))).await?;
    while sqlx::query_scalar::<_, i64>("SELECT min(position) FROM jobs.stream_record").fetch_one(&pool).await? < 20 {
        schema.maintain(&pool).await?;
        schema.retire_partitions(&mut *pool.acquire().await?).await?;
    }
    first.complete(Outcome::Completed).await?;
    let mut positions = Vec::new();
    while positions.last() != Some(&24) {
        let next = work(&reader).await?;
        positions.extend(next.envelope().position);
        next.complete(Outcome::Completed).await?;
    }
    let groups = schema.statistics(&pool).await?.consumer_groups;
    let dropped = groups.iter().map(|group| group.dropped).sum::<u64>();
    assert_eq!((dropped, positions), (10, (1..10).chain(20..25).collect()), "the records the group never read, and the positions it read after its first");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_group_has_nothing_left_to_read_once_its_records_expired_though_a_dump_holds_their_tables() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let stored = |name, partition_size| stream(name, StreamStorage { partition_size, max_bytes: None });
    let pool = installed(&server, "dumped", &[stored("events", const { NonZero::new(100).unwrap() }), stored("other", const { NonZero::new(10).unwrap() })]).await?;
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, [("events", 5), ("other", 10)].into_iter().flat_map(|(name, records)| core::iter::repeat_n((name, &job), records))).await?;
    schema.maintain(&pool).await?;
    aged(&pool, "true").await?;
    let mut dump = pool.begin().await?;
    sqlx::query("LOCK TABLE jobs.stream_record IN ACCESS SHARE MODE").execute(&mut *dump).await?;
    schema.maintain(&pool).await?;
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    tokio::select! {
        early = work(&reader) => return Err(format!("{early:?} though every record expired").into()),
        opened = until(&pool, "EXISTS (SELECT FROM jobs.consumer_group)") => opened?,
    }
    let groups = schema.statistics(&pool).await?.consumer_groups;
    assert_eq!(groups.iter().map(|group| (group.lag, group.dropped)).collect::<Vec<_>>(), [(0, 0)], "what the group still has to read, and what it counts as dropped");
    dump.rollback().await?;
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_replayed_dead_letter_holds_its_reader_at_the_limit_until_it_ends() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let events = stream("events", StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None });
    let pool = installed(&server, "replayed", &[local(ORDERS), events]).await?;
    let reader = Postgres::new(pool.clone(), schema.clone()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let order = NewJob::new(&7)?.with_key("order-7".to_owned());
    let job = NewJob::new(&1)?;
    schema.queue("events").typed().send(&pool, &order).await?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 3)).await?;
    let dead = work(&reader).await?;
    let id = dead.envelope().lease.id;
    dead.complete(Outcome::Failed { reason: None }).await?;
    for _ in 1..4 {
        let next = work(&reader).await?;
        next.complete(Outcome::Completed).await?;
    }
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 2)).await?;
    let letters = async |group: &str| {
        let filter = DeadLetterFilter { limit: NonZero::<u16>::MIN, key: Some("order-7".to_owned()), group: Some(group.to_owned()), .. };
        schema.queue("events").dead_letters(&pool, filter).await
    };
    let matching = letters("mail").await?;
    let [letter] = matching.as_array().ok_or_else(|| format!("expected the failed order, got {matching:?}"))?;
    assert_eq!((letter.id, letter.key.as_deref()), (id, Some("order-7")));
    assert_matches!(letters("audit").await?.as_slice(), []);
    let seek = schema.stream("events").group("mail").seek(&pool, InitialPosition::Start).await?;
    let delete = schema.stream("events").group("mail").delete(&pool).await?;
    assert_eq!([seek, delete], [GroupChange::HeldDeadLetters; 2], "moving the group cannot erase an unreleased failure");
    let refused = schema.queue(ORDERS).replay(&pool, letter.occurrence()).await?;
    let replayed = schema.queue("events").replay(&pool, letter.occurrence()).await?;
    assert_eq!((refused, replayed), (Replay::Unavailable, Replay::Queued), "only the stream can replay its dead letter");
    let again = work(&reader).await?;
    assert_eq!((again.envelope().lease.id, again.envelope().position), (id, Some(0)), "the dead letter replayed behind its reader");
    let stats = schema.queue("events").statistics(&pool).await?;
    assert_matches!(stats.queues.as_slice(), []);
    assert_matches!(stats.consumer_groups.as_slice(), [group] if (group.position, group.oldest_unfinished, group.blocked, group.lag) == (4, Some(0), true, 3));
    let next = sqlx::query_scalar::<_, i64>("SELECT l.position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, 'mail', true) l").fetch_optional(&pool).await?;
    assert_eq!(next, None, "the reader cannot advance past its lookahead limit");
    again.complete(Outcome::Completed).await?;
    assert_eq!(work(&reader).await?.envelope().position, Some(4), "the next record once the replayed one ended");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_new_group_begins_at_the_first_record_though_it_opens_while_that_one_is_being_stored() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "opening", &[stream("events", StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes: None })]).await?;
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
    let mut storing = pool.begin().await?;
    schema.maintain(&mut *storing).await?;
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let opened = {
        let mut opening = pin!(work(&reader));
        tokio::select! {
            early = &mut opening => return Err(format!("{early:?} before the records were stored").into()),
            waiting = until(&pool, "EXISTS (SELECT FROM jobs.consumer_group)") => waiting?,
        }
        storing.commit().await?;
        schema.queue("events").typed().send(&pool, &job).await?;
        opening.await?
    };
    let dropped = schema.statistics(&pool).await?.consumer_groups.iter().map(|group| group.dropped).sum::<u64>();
    assert_eq!((opened.envelope().position, dropped), (Some(0), 0), "the first position a new group reads, and what it counts as dropped");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn records_stored_between_the_plan_and_the_snapshot_of_a_statement_are_not_passed_over() -> Result<(), Box<dyn Error>> {
    const PLANNED_AT: &str = "CREATE FUNCTION jobs.planned_at() RETURNS timestamptz LANGUAGE plpgsql IMMUTABLE AS
        $$ BEGIN PERFORM pg_advisory_xact_lock_shared(1); RETURN clock_timestamp(); END $$;
        DO $$ BEGIN EXECUTE replace(pg_get_functiondef('jobs.feed_group'::regproc), 'jobs.now() as at', 'jobs.planned_at() as at'); END $$";
    const FEED: &str = "SELECT jobs.feed_group('events', 'mail', NULL, 1, true, NULL)";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "planned", &[stream("events", StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes: None })]).await?;
    let job = NewJob::new(&1)?;
    let store = || sqlx::query("SELECT jobs.append_records('events')");
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
    store().execute(&pool).await?;
    sqlx::query("SELECT jobs.feed_group('events', 'mail', NULL, 1, false, 10)").execute(&pool).await?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
    sqlx::raw_sql(PLANNED_AT).execute(&pool).await?;
    let (mut storing, mut planning) = (pool.begin().await?, pool.acquire().await?);
    let (storer, planner) = (pid(&mut storing).await?, pid(&mut planning).await?);
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *storing).await?;
    store().execute(&mut *storing).await?;
    {
        let mut feeding = pin!(sqlx::query(FEED).execute(&mut *planning));
        tokio::select! {
            early = &mut feeding => return Err(format!("{early:?} before the records were stored").into()),
            waiting = until(&pool, format!("{storer} = ANY(pg_blocking_pids({planner}))")) => waiting?,
        }
        storing.commit().await?;
        feeding.await?
    };
    sqlx::query(FEED).execute(&pool).await?;
    let read = "SELECT ARRAY(SELECT stream_position FROM jobs.job ORDER BY 1), (SELECT sum(dropped_records) FROM jobs.consumer_group)::bigint";
    assert_eq!(sqlx::query_as::<_, (Vec<i64>, i64)>(read).fetch_one(&pool).await?, ((10..20).collect(), 0), "positions read, and records counted as dropped");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_worker_with_one_slot_reads_on_beside_a_run_that_waits_for_another_version() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "pinned", &[stream("events", StreamStorage::default())]).await?;
    let send = async |number: i32| schema.stream("events").typed().send(&pool, &NewJob::new(&number)?).await;
    let lease = || sqlx::query_scalar::<_, i64>("SELECT position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', 'v2', 'mail', true)").fetch_optional(&pool);
    send(1).await?;
    assert_eq!(lease().await?, Some(0));
    sqlx::query("UPDATE jobs.job SET delivery = NULL, visible_at = jobs.now(), run_version = 'v1', routed = true").execute(&pool).await?;
    send(2).await?;
    assert_eq!(lease().await?, Some(1), "the record behind a run that this worker cannot take");
    Ok(server.drop_database(&pool).await?)
}

// --- [DEADLINES]

#[rstest]
#[case::on_a_paused_queue("UPDATE jobs.queue SET paused = true")]
#[case::behind_a_delay("UPDATE jobs.job SET visible_at = deadline + interval '1 hour'")]
#[case::for_a_version_without_a_worker("UPDATE jobs.job SET run_version = 'v0', routed = true")]
#[tokio::test]
async fn a_job_past_its_deadline_ends_where_no_worker_looks_and_a_replay_starts_the_same_length_again(#[case] waits: &'static str) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "expired", &[local(ORDERS)]).await?;
    let orders = schema.queue(ORDERS);
    let deadline = const { PositiveDuration::new(Duration::from_mins(5)).unwrap() };
    let id = orders.typed().send(&pool, &NewJob::new(&1)?.with_key("order-7".to_owned()).with_deadline(deadline)).await?;
    sqlx::query(waits).execute(&pool).await?;
    maintained(&pool).await?;
    assert_eq!(orders.status(&pool, id).await?, Some(JobStatus::Pending { leased: false }), "before the deadline");
    sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + interval '5 minutes'").execute(&pool).await?;
    maintained(&pool).await?;
    let letters = orders.dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected the expired job, got {letters:?}"))?;
    assert_eq!((letter.id, letter.cause), (id, DeadLetterCause::Expired));
    let next = orders.typed().send(&pool, &NewJob::new(&2)?.with_key("order-7".to_owned())).await?;
    assert_ne!(next, id, "its key is free");
    assert!(orders.cancel(&pool, next).await?);
    assert_eq!(orders.replay(&pool, letter.occurrence()).await?, Replay::Queued);
    let remaining = sqlx::query_scalar::<_, bool>("SELECT deadline - jobs.now() BETWEEN interval '4 minutes' AND interval '5 minutes' FROM jobs.job WHERE id = $1").bind(id);
    assert!(remaining.fetch_one(&pool).await?, "the time a replayed job has left");
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::past_it(5, DeadLetterCause::Expired)]
#[case::before_it(4, DeadLetterCause::Attempts)]
#[tokio::test]
async fn the_last_attempt_of_a_job_leaves_the_cause_that_its_deadline_gives_by_the_clock_of_the_store(#[case] minutes: u64, #[case] cause: DeadLetterCause) -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "overdue", &[local(ORDERS)]).await?;
    let [deadline, lease] = const { [PositiveDuration::new(Duration::from_mins(5)).unwrap(), PositiveDuration::new(Duration::from_hours(24)).unwrap()] };
    let config = WorkerConfig { lease, retry: RetryPolicy { attempts: NonZero::<u32>::MIN, ..RetryPolicy::default() }, ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), config);
    let id = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?.with_deadline(deadline)).await?;
    let attempt = work(&worker).await?;
    sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + $1").bind(Duration::from_mins(minutes)).execute(&pool).await?;
    attempt.complete(Outcome::Retry { delay: None, reason: Some("card declined".to_owned()) }).await?;
    let letters = schema.queue(ORDERS).dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    let ended = letters.into_iter().map(|letter| (letter.id, letter.cause, letter.attempt, letter.failure)).collect::<Vec<_>>();
    assert_eq!(ended, [(id, cause, 1, Some("card declined".to_owned()))]);
    worker.close().await?;
    Ok(server.drop_database(&pool).await?)
}

// --- [WORKERS]

#[tokio::test]
async fn an_origin_that_leaves_takes_only_what_nobody_else_can_and_keeps_its_mark_over_a_restart() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "leaving", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let [former, latter] = ["r1", "r2"].map(|release| WorkerOrigin { process: "work".to_owned(), release: release.to_owned() });
    let worker = |version: &str, origin: &WorkerOrigin| {
        let config = WorkerConfig { version: Some(version.to_owned()), origin: Some(origin.clone()), replica: Some(format!("{}-1", origin.release)), ..WorkerConfig::default() };
        jobs.queue(ORDERS.to_owned(), config)
    };
    let present = async |count: usize| until(&pool, format!("(SELECT count(*) = {count} FROM jobs.worker WHERE present_until > jobs.now())")).await;
    let send = async |number: i32| schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&number)?).await;
    let first = worker("v1", &former);
    let run = send(1).await?;
    let mut started = work(&first).await?;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await?;
    started.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    first.close().await?;
    schema.drain(&pool, core::slice::from_ref(&former)).await?;
    let restarted = worker("v1", &former);
    let staying = worker("v2", &latter);
    present(2).await?;
    let replicas = schema.queue(ORDERS).statistics(&pool).await?.workers.into_iter().map(|worker| (worker.replica, worker.is_leaving)).collect::<BTreeSet<_>>();
    assert_eq!(replicas, BTreeSet::from([(Some("r1-1".to_owned()), true), (Some("r2-1".to_owned()), false)]), "each copy, and whether it leaves");
    assert_eq!(leased(&pool, ORDERS, Some(("v2", &latter))).await?, None, "the run of a version whose worker lives");
    assert_eq!(leased(&pool, ORDERS, Some(("v1", &former))).await?, Some(run), "the run that only the leaving origin can finish");
    let fresh = send(2).await?;
    assert_eq!(leased(&pool, ORDERS, Some(("v1", &former))).await?, None, "a new job beside a worker that stays");
    assert_eq!(leased(&pool, ORDERS, Some(("v2", &latter))).await?, Some(fresh));
    staying.close().await?;
    let last = send(3).await?;
    assert_eq!(leased(&pool, ORDERS, Some(("v1", &former))).await?, Some(last), "a new job once nobody else is there");
    let returned = worker("v2", &latter);
    present(2).await?;
    schema.resume(&pool, core::slice::from_ref(&former)).await?;
    let shared = send(4).await?;
    assert_eq!(leased(&pool, ORDERS, Some(("v1", &former))).await?, Some(shared), "a new job after the mark is taken back");
    for worker in [restarted, returned] {
        worker.close().await?;
    }
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn open_work_names_the_last_origin_of_a_suspended_run_after_its_process_was_scaled_to_zero() -> Result<(), Box<dyn Error>> {
    const OTHERS: &str = "INSERT INTO jobs.worker (id, queue, process, release, version, slots, settled, handled, handling, settling, leasing, present_until)
        SELECT uuidv7(), 'orders', process, release, 'v1', 1, 1, '1 s', '{}', '{}', false, jobs.now() + presence::interval
        FROM (VALUES ('work', 'r0', '-1 day'), (NULL, NULL, '1 day')) other (process, release, presence)";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "open_work", &[local(ORDERS)]).await?;
    let origin = WorkerOrigin { process: "work".to_owned(), release: "r1".to_owned() };
    let config = WorkerConfig { version: Some("v1".to_owned()), origin: Some(origin.clone()), ..WorkerConfig::default() };
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), config);
    let id = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?).await?;
    let slept = work(&worker).await?.sleep(Duration::from_hours(24 * 30)).await;
    assert_matches!(slept, Err(Pause::Suspended));
    worker.close().await?;
    sqlx::query(OTHERS).execute(&pool).await?;
    maintained(&pool).await?;
    let open = schema.open_work(&pool).await?;
    let [runs] = open.as_array().ok_or_else(|| format!("expected the runs of one version, got {open:?}"))?;
    assert_eq!((runs.queue.as_str(), runs.version.as_deref(), runs.leased, runs.suspended, runs.waiting), (ORDERS, Some("v1"), 0, 1, 0));
    assert_eq!(runs.origins, core::slice::from_ref(&origin), "neither a release before it nor a worker without an origin");
    assert_eq!([runs.needs(|worker| *worker == origin), runs.needs(|worker| worker.release == "r2")], [true, false], "whether the runs need this origin, or another one");
    assert!(schema.queue(ORDERS).cancel(&pool, id).await?);
    maintained(&pool).await?;
    assert_eq!(schema.open_work(&pool).await?, Vec::new(), "once the run has ended");
    sqlx::query("UPDATE jobs.worker SET present_until = present_until - interval '9 days'").execute(&pool).await?;
    maintained(&pool).await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.worker").fetch_one(&pool).await?, 0, "workers a week after the last one ended");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_backlog_counts_up_to_its_limit_and_knows_the_time_of_an_attempt_without_a_worker() -> Result<(), Box<dyn Error>> {
    const ENDED: &str = "INSERT INTO jobs.worker (id, queue, process, release, version, slots, settled, handled, handling, settling, leasing, present_until)
        SELECT uuidv7(), 'orders', 'work', release, version, 1, settled, handled::interval, '{}', '{}', false, jobs.now() - age::interval
        FROM (VALUES ('r1', 'v1', 10, '100 s', '1 hour'), ('r2', 'v2', 2, '4 s', '1 min'), ('r2', 'v2', 0, '0', '1 s')) ended (release, version, settled, handled, age)";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "backlog", &[local(ORDERS)]).await?;
    let backlog = async || {
        let [queue] = <[Backlog; 1]>::try_from(schema.backlog(&pool, const { NonZero::new(3).unwrap() }).await?).map_err(|queues| format!("expected one queue, got {queues:?}"))?;
        Ok::<_, Box<dyn Error>>(queue)
    };
    let empty = backlog().await?;
    assert_eq!((empty.ready, empty.oldest_ready, empty.next_visible, empty.mean_attempt), (0, None, None, None));
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, core::iter::repeat_n((ORDERS, &job), 5)).await?;
    schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?.with_delay(PositiveDuration::week())).await?;
    leased(&pool, ORDERS, None).await?.ok_or("a job to lease")?;
    sqlx::query(ENDED).execute(&pool).await?;
    maintained(&pool).await?;
    let waiting = backlog().await?;
    assert_eq!((waiting.ready, waiting.leased, waiting.workers.as_slice()), (3, 1, [].as_slice()), "ready jobs up to the limit, and the one leased");
    assert_eq!(waiting.origins, [WorkerOrigin { process: "work".to_owned(), release: "r2".to_owned() }], "who worked the queue last");
    assert!(waiting.oldest_ready.is_some() && waiting.next_visible.is_some_and(|wait| wait.as_hours() > 6 * 24), "{waiting:?}");
    assert_eq!(waiting.mean_attempt.map(|mean| mean.as_millis()), Some(4_666), "two seconds of the newer version and ten of the older, which counts half as much");
    schema.queue(ORDERS).pause(&pool, true).await?;
    let paused = backlog().await?;
    assert_eq!((paused.ready, paused.leased), (0, 1), "what a worker could take while the queue is paused");
    Ok(server.drop_database(&pool).await?)
}

// --- [CONCURRENCY]

#[tokio::test]
async fn an_idle_lease_reads_as_little_over_many_delayed_jobs_as_over_none_and_writes_nothing() -> Result<(), Box<dyn Error>> {
    const FILL: &str =
        "INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at) SELECT uuidv7(), 'orders', '1', now() + interval '1 day' + n * interval '1 ms', now() FROM generate_series(1, 100000) n";
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "idle", &[local(ORDERS), local("empty")]).await?;
    sqlx::raw_sql(FILL).execute(&pool).await?;
    sqlx::raw_sql("VACUUM ANALYZE jobs.job").execute(&pool).await?;
    let mut session = pool.begin().await?;
    let mut pages = Vec::new();
    for queue in ["empty", ORDERS, "empty", ORDERS] {
        let lease = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT FROM jobs.lease('{queue}', ARRAY[uuidv7()], 5, '1 min', NULL)");
        let Json(plan) = sqlx::query_scalar::<_, Json<Value>>(AssertSqlSafe(lease)).fetch_one(&mut *session).await?;
        pages.push(["Shared Hit Blocks", "Shared Read Blocks"].iter().filter_map(|blocks| plan.pointer(&format!("/0/Plan/{blocks}"))?.as_u64()).sum::<u64>());
    }
    let is_unwritten = sqlx::query_scalar::<_, bool>("SELECT pg_current_xact_id_if_assigned() IS NULL").fetch_one(&mut *session).await?;
    session.rollback().await?;
    assert!(matches!(pages.as_slice(), [.., empty, full] if *full <= empty + 8), "{pages:?} pages for an empty queue and one with 100,000 delayed jobs, in turn");
    assert!(is_unwritten, "four idle leases took a transaction ID");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_job_locked_before_the_clock_was_read_is_found_after_maintenance() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "floor", &[local(ORDERS)]).await?;
    let hour = const { PositiveDuration::new(Duration::from_hours(1)).unwrap() };
    let id = schema.queue(ORDERS).typed().send(&pool, &NewJob::new(&1)?.with_delay(hour)).await?;
    let mut writing = pool.begin().await?;
    let earlier = sqlx::query_scalar::<_, String>("SELECT jobs.now()::text FROM jobs.job FOR UPDATE").fetch_one(&mut *writing).await?;
    for _ in 0..2 {
        maintained(&pool).await?;
    }
    sqlx::query("UPDATE jobs.job SET visible_at = $1::timestamptz").bind(earlier).execute(&mut *writing).await?;
    writing.commit().await?;
    maintained(&pool).await?;
    assert_eq!(leased(&pool, ORDERS, None).await?, Some(id));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_record_waits_for_an_earlier_one_of_its_key_whose_row_another_session_holds() -> Result<(), Box<dyn Error>> {
    const LEASE: &str = "SELECT id, delivery FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, 'mail', true)";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "behind", &[stream("events", StreamStorage::default())]).await?;
    let send = async |number: i32| schema.queue("events").typed().send(&pool, &NewJob::new(&number)?.with_key("order-7".to_owned())).await;
    send(1).await?;
    let (id, delivery) = sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).fetch_one(&pool).await?;
    send(2).await?;
    let mut holding = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *holding).await?;
    assert_eq!(sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).fetch_optional(&pool).await?, None, "the second record while the first one runs");
    let waits = sqlx::query_scalar::<_, bool>("SELECT visible_at = 'infinity' FROM jobs.job WHERE stream_position = 1").fetch_one(&pool).await?;
    assert!(waits, "a record behind a running one of its key counts as ready");
    holding.rollback().await?;
    sqlx::query("SELECT jobs.complete($1, $2)").bind(id).bind(delivery).execute(&pool).await?;
    assert!(sqlx::query_as::<_, (Uuid, Uuid)>(LEASE).fetch_optional(&pool).await?.is_some(), "the second record once the first one ended");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn cancelling_a_record_beside_the_replay_of_an_earlier_one_of_its_key_ends_both() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "crossing", &[stream("events", StreamStorage::default())]).await?;
    let events = schema.stream("events");
    let reader = Postgres::new(pool.clone(), schema.clone()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    for number in 0..2 {
        events.typed().send(&pool, &NewJob::new(&number)?.with_key("order-7".to_owned())).await?;
    }
    work(&reader).await?.complete(Outcome::Failed { reason: None }).await?;
    let later = work(&reader).await?;
    let id = later.envelope().lease.id;
    later.complete(Outcome::Retry { delay: Some(Duration::from_hours(1)), reason: None }).await?;
    reader.close().await?;
    let letters = events.dead_letters(&pool, NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure, got {letters:?}"))?;
    let mut holding = pool.begin().await?;
    sqlx::query("SELECT FROM jobs.job WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *holding).await?;
    let holder = pid(&mut holding).await?;
    let releasing = async {
        until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {holder} = ANY(pg_blocking_pids(pid)))")).await?;
        until(&pool, "(SELECT count(*) = 2 FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock')").await?;
        Ok::<_, Box<dyn Error>>(holding.rollback().await?)
    };
    let (cancelled, replayed, released) = tokio::join!(events.cancel(&pool, id), events.replay(&pool, letter.occurrence()), releasing);
    released?;
    assert_eq!((cancelled?, replayed?), (true, Replay::Queued));
    Ok(server.drop_database(&pool).await?)
}

// --- [LIVE_READING]

#[tokio::test]
async fn a_client_follows_a_stream_and_learns_what_it_missed() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let stored = stream("events", StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None });
    let pool = installed(&server, "followed", core::slice::from_ref(&stored)).await?;
    let postgres = Postgres::new(pool.clone(), schema.clone()).with_notifications(PgConnectOptions::clone(&pool.connect_options()));
    let events = schema.stream("events");
    let send = async |number: i32| events.typed().send(&pool, &NewJob::new(&number)?).await;
    send(0).await?;
    let below = sqlx::query("SELECT jobs.stream_cursor('events', at_position => -1)").execute(&pool).await;
    assert_eq!(sqlstate(below)?.as_deref(), Some("JB003"), "a position below the first one");
    let opened = events.cursor(&pool, InitialPosition::End).await?;
    let mut following = pin!(postgres.follow("events".to_owned(), opened, const { NonZero::new(10).unwrap() }));
    let mut received = Vec::new();
    for number in 1..4 {
        let (page, sent) = tokio::join!(timeout(Duration::from_secs(30), following.next()), send(number));
        sent?;
        match page?.ok_or("the stream ended")?? {
            StreamPage::Records(records) => received.extend(records),
            gap @ StreamPage::Gap { .. } => return Err(format!("{gap:?} while nothing expired").into()),
        }
    }
    assert_eq!(received.iter().map(|record| (record.position, record.payload.get())).collect::<Vec<_>>(), [(1, "1"), (2, "2"), (3, "3")]);
    let last = received.last().map(|record| record.cursor.clone()).ok_or("no record")?;
    let read = async |after: &Cursor| events.records(&pool, after, NonZero::<u16>::MAX).await;
    assert_matches!(read(&Cursor::from(last.to_string())).await?, StreamPage::Records(records) if records.is_empty());
    for number in 4..7 {
        send(number).await?;
    }
    until(&pool, "jobs.append_records('events') = 0 AND NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    aged(&pool, "position < 6").await?;
    let behind = events.cursor(&pool, InitialPosition::At(4)).await?;
    maintained(&pool).await?;
    let StreamPage::Gap { lost, resume } = read(&behind).await? else { return Err("no gap after two records expired unread".into()) };
    assert_eq!(lost, Some(2), "records that expired behind the cursor");
    assert_matches!(read(&resume).await?, StreamPage::Records(records) if records.iter().map(|record| record.position).eq([6]));
    sqlx::raw_sql("UPDATE jobs.stream SET generation = uuidv7()").execute(&pool).await?;
    let StreamPage::Gap { lost: None, resume } = read(&resume).await? else { return Err("no gap for a cursor of a stream that was made again".into()) };
    assert_matches!(read(&resume).await?, StreamPage::Records(records) if records.iter().map(|record| record.position).eq([6]));
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[case::short_of_the_cursor(0)]
#[case::past_the_cursor(4)]
#[tokio::test]
async fn a_client_of_a_restored_stream_goes_on_with_the_first_record_it_has_not_seen(#[case] sent_since: i32) -> Result<(), Box<dyn Error>> {
    const LATE: &str = "SELECT jobs.append_records('events');
        INSERT INTO jobs.stream_buffer (id, stream, payload, sent_at) VALUES (uuidv7(), 'events', '99', now() - interval '1 hour')";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "restored", &[stream("events", StreamStorage::default())]).await?;
    let events = schema.stream("events");
    let send = async |number: i32| events.typed().send(&pool, &NewJob::new(&number)?).await;
    for number in 0..5 {
        send(number).await?;
    }
    let seen = events.cursor(&pool, InitialPosition::End).await?;
    sqlx::raw_sql("DELETE FROM jobs.stream_record WHERE position >= 3; UPDATE jobs.stream SET next_position = 3").execute(&pool).await?;
    for number in 10..10 + sent_since {
        send(number).await?;
    }
    sqlx::raw_sql(LATE).execute(&pool).await?;
    let read = async |after: &Cursor| events.records(&pool, after, NonZero::<u16>::MAX).await;
    let StreamPage::Gap { lost: None, resume: mut cursor } = read(&seen).await? else { return Err("the stream went on as if nothing had happened".into()) };
    let mut received = Vec::new();
    while let StreamPage::Records(records) = read(&cursor).await?
        && let Some(last) = records.last()
    {
        cursor = last.cursor.clone();
        received.append(&mut records.iter().map(|record| Ok((record.position, record.decode::<i32>()?))).collect::<Result<Vec<_>, Box<dyn Error>>>()?);
    }
    assert_eq!(received, (3..).zip((10..10 + sent_since).chain([99])).collect::<Vec<_>>(), "also the one that a sender with an outage behind it delivers last");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_reader_behind_an_append_that_rolls_back_gets_the_record_all_the_same() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "undone", &[stream("events", StreamStorage::default())]).await?;
    let events = schema.stream("events");
    let start = events.cursor(&pool, InitialPosition::End).await?;
    events.typed().send(&pool, &NewJob::new(&1)?).await?;
    let mut storing = pool.begin().await?;
    let storer = pid(&mut storing).await?;
    sqlx::query("SELECT jobs.append_records('events')").execute(&mut *storing).await?;
    let mut reading = pin!(events.records(&pool, &start, NonZero::<u16>::MAX));
    tokio::select! {
        early = &mut reading => return Err(format!("{early:?} before the record was stored").into()),
        waiting = until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {storer} = ANY(pg_blocking_pids(pid)))")) => waiting?,
    }
    storing.rollback().await?;
    assert_matches!(reading.await?, StreamPage::Records(records) if records.iter().map(|record| record.position).eq([0]));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn records_expire_from_the_oldest_on_so_no_page_has_a_hole() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "holes", &[stream("events", StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes: None })]).await?;
    let events = schema.stream("events");
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 16)).await?;
    until(&pool, "jobs.append_records('events') = 0 AND NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    aged(&pool, "position < 12 AND position <> 7").await?;
    maintained(&pool).await?;
    let start = events.cursor(&pool, InitialPosition::At(8)).await?;
    assert_matches!(events.records(&pool, &start, NonZero::<u16>::MAX).await?, StreamPage::Records(records) if records.iter().map(|record| record.position).eq(8..16));
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn an_expired_partition_waits_for_an_open_dump_while_records_are_stored_and_read_beside_it() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "detached", &[stream("events", StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None })]).await?;
    let events = schema.stream("events");
    let job = NewJob::new(&1)?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 2)).await?;
    sqlx::query("SELECT jobs.append_records('events')").execute(&pool).await?;
    let mut dump = pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ").await?;
    sqlx::query("SELECT count(*) FROM jobs.stream_record").execute(&mut *dump).await?;
    aged(&pool, "true").await?;
    maintained(&pool).await?;
    let mut owner = pool.acquire().await?;
    sqlx::query("SET lock_timeout = '100ms'").execute(&mut *owner).await?;
    assert_matches!(schema.retire_partitions(&mut owner).await, Err(JobsError::SchemaInUse { .. }), "while the dump is open");
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 2)).await?;
    let start = events.cursor(&pool, InitialPosition::Start).await?;
    assert_matches!(events.records(&pool, &start, NonZero::<u16>::MAX).await?, StreamPage::Records(records) if records.iter().map(|record| record.position).eq([2, 3]));
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM jobs.stream_record").fetch_one(&mut *dump).await?, 2, "what the dump still reads");
    dump.rollback().await?;
    schema.retire_partitions(&mut owner).await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT first_position FROM jobs.stream_partition ORDER BY 1").fetch_all(&pool).await?, [2, 4]);
    Ok(server.drop_database(&pool).await?)
}

// --- [BATCHES]

#[tokio::test]
async fn a_batch_of_large_messages_stays_within_the_memory_of_one_operation() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "batches", &[local(ORDERS), remote("mail")]).await?;
    let large = NewJob::new(&"a".repeat(100_000))?;
    schema.send_batch(&pool, (0..200).map(|number| (if number % 2 == 0 { ORDERS } else { "mail" }, &large))).await?;
    sqlx::query("UPDATE jobs.queue SET receiver = uuidv7() WHERE name = 'mail'").execute(&pool).await?;
    let sizes = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT (SELECT sum(octet_length(payload::text)) FROM jobs.lease('orders', ARRAY(SELECT uuidv7() FROM generate_series(1, 100)), 5, '1 min', NULL)),
                (SELECT octet_length(batch::text) FROM jobs.queue q CROSS JOIN LATERAL jobs.next_batch(
                    json_build_object('origin', q.receiver, 'routes', json_build_object(q.name, json_build_object('route', q.route))), '{}')
                 WHERE q.name = 'mail')::bigint,
                pg_size_bytes(current_setting('work_mem'))",
    );
    let (leased, relayed, most) = sizes.fetch_one(&pool).await?;
    assert!((100_000..=most).contains(&leased) && (100_000..=most + 4_096).contains(&relayed), "{leased} bytes leased and {relayed} relayed at once, where an operation may take {most}");
    Ok(server.drop_database(&pool).await?)
}
