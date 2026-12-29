use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::iproduct;
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_jobs::postgres::schema::{Contents, QueueDefinition, QueueLocation, Schema, StreamStorage};
use zirbana_jobs::{
    DeadLetterCause, DeadLetterFilter, EffectOutcome, ErrorCode, GroupChange, InitialPosition, JobsError, NewJob, Outcome, PositiveDuration, Postgres, Replay, Schedule, StepError, WorkerConfig,
};
use zirbana_jobs_tests::postgres::{installed, local, remote, stream};
use zirbana_jobs_tests::versions::an_older_version_finishes_its_runs_and_takes_no_new_job;
use zirbana_jobs_tests::work;
use zirbana_postgres::roles::privileges::grant_schema;
use zirbana_postgres_tests::{PASSWORD, SharedServer, sqlstate, until};

use super::queue::Held;

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";

#[derive(Debug, Clone, Copy)]
enum Planned {
    GroupAtTheEnd,
    Retention,
}

fn purposes(name: &str) -> [QueueDefinition; 4] {
    let moved = QueueDefinition { location: QueueLocation::Remote { app: "mail".to_owned(), database: Some("main/spare".to_owned()), is_stream: false }, ..local(name) };
    [local(name), stream(name, StreamStorage::default()), remote(name), moved]
}

fn code<T>(answer: Result<T, JobsError>) -> Option<ErrorCode> { answer.err().and_then(|refusal| refusal.code()) }

async fn defined(pool: &PgPool, name: &str) -> Result<Option<QueueDefinition>, JobsError> { Ok(Schema::default().queue(pool, name).await?.map(|queue| queue.definition)) }

async fn pid(connection: &mut PgConnection) -> Result<i32, sqlx::Error> { sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(connection).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PURPOSE]

#[tokio::test]
async fn a_queue_changes_its_purpose_only_once_no_open_or_committed_send_remains() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "purpose", &[]).await?;
    let rows = iproduct!(0..4_usize, 0..4_usize, [true, false]).filter(|(from, to, _)| from != to);
    let changed = stream::iter(rows).map(async |(from, to, commits)| {
        let name = format!("queue-{from}-{to}-{commits}");
        let [held, wanted] = [from, to].map(|purpose| purposes(&name).into_iter().nth(purpose).unwrap_or_else(|| local(&name)));
        schema.define(&pool, &held).await?;
        let (mut sending, mut changing) = (pool.acquire().await?, pool.acquire().await?);
        let (sender, changer) = (pid(&mut sending).await?, pid(&mut changing).await?);
        let mut open = sending.begin().await?;
        schema.send(&mut *open, &name, &NewJob::new(&1)?).await?;
        let answer = {
            let mut change = pin!(schema.define(&mut *changing, &wanted));
            tokio::select! {
                early = &mut change => return Err(format!("{early:?} while a send to {name} was open").into()),
                waiting = until(&pool, format!("{sender} = ANY(pg_blocking_pids({changer}))")) => waiting?,
            }
            if commits {
                open.commit().await?
            } else {
                open.rollback().await?
            }
            change.await
        };
        assert_eq!(code(answer), commits.then_some(ErrorCode::WrongQueueKind), "{held:?} to {wanted:?} where committing is {commits}, as a relay of the old destination can still deliver what waits");
        assert_eq!(defined(&pool, &name).await?, Some(if commits { held } else { wanted }), "the definition afterwards");
        Ok::<_, Box<dyn Error>>(())
    });
    for outcome in changed.buffer_unordered(3).collect::<Vec<_>>().await {
        outcome?;
    }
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
            schema.send(&pool, ORDERS, &NewJob::new(&1)?).await?;
            work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        }
        Remains::Signal => _ = schema.signal(&pool, ORDERS, "paid", &1).await?,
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
    assert!(schema.retire(&pool, ORDERS).await?, "retiring the queue");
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
    let waiting = schema.send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    assert!(schema.retire(&pool, ORDERS).await?, "retiring the queue");
    assert_eq!(code(schema.send(&pool, ORDERS, &NewJob::new(&2)?).await), Some(ErrorCode::QueueRetired), "a send after retirement");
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
    let marker = schema.send(&pool, ORDERS, &NewJob::new(&3)?).await?;
    let reopened = scheduled()?;
    assert_eq!(work(&reopened).await?.envelope().lease.id, marker, "the schedule goes on from its last time");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_paused_queue_accepts_sends_and_hands_them_over_when_it_resumes() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "paused", &[local(ORDERS)]).await?;
    let worker = Postgres::new(pool.clone(), Schema::default()).queue(ORDERS.to_owned(), WorkerConfig::default());
    assert_eq!([schema.pause(&pool, ORDERS, true).await?, schema.pause(&pool, ORDERS, true).await?], [true, false], "pausing twice");
    let sent = schema.send(&pool, ORDERS, &NewJob::new(&1)?).await?;
    assert!(timeout(Duration::from_millis(500), worker.poll(1)).await.is_err(), "a paused queue handed work over");
    assert!(schema.pause(&pool, ORDERS, false).await?, "resuming");
    assert_eq!(code(schema.pause(&pool, "unknown", false).await), Some(ErrorCode::UnknownQueue), "resuming a queue this database lacks");
    assert_eq!(work(&worker).await?.envelope().lease.id, sent);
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
    schema.send(&pool, ORDERS, &NewJob::new(&"finished")?).await?;
    work(&first).await?.complete(Outcome::Completed).await?;
    schema.send(&pool, ORDERS, &NewJob::new(&"started")?).await?;
    let started = work(&second).await?;
    let id = started.envelope().lease.id;
    started.step("charge", async || Ok::<_, JobsError>(1)).await?;
    started.complete(Outcome::Retry { delay: Some(Duration::from_millis(1)), reason: None }).await?;
    schema.send(&pool, ORDERS, &NewJob::new(&"fresh")?).await?;
    let route = || schema.route_to_version(&pool, ORDERS, "v1", None);
    assert_eq!([route().await?, route().await?], [1, 0], "only the started workflow changes version, once");
    assert_eq!(work(&first).await?.envelope().lease.id, id, "the run after it was routed to v1");
    assert_eq!(work(&second).await?.envelope().decode::<&str>()?, "fresh", "a new job beside it");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn an_older_version_in_postgresql_finishes_its_runs_and_takes_no_new_job() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let pool = installed(&server, "draining", &[local(ORDERS)]).await?;
    an_older_version_finishes_its_runs_and_takes_no_new_job(&Held { pool: pool.clone(), jobs: Postgres::new(pool.clone(), Schema::default()), name: ORDERS.to_owned() }).await?;
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn an_older_version_that_paused_for_longer_than_its_lease_takes_no_new_job_from_the_newer_one() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let schema = Schema::default();
    let pool = installed(&server, "paused_version", &[local(ORDERS)]).await?;
    let jobs = Postgres::new(pool.clone(), schema.clone());
    let worker = |version: &str| jobs.queue(ORDERS.to_owned(), WorkerConfig { version: Some(version.to_owned()), ..WorkerConfig::default() });
    for version in ["v1", "v2"] {
        let started = worker(version);
        schema.send(&pool, ORDERS, &NewJob::new(&version)?).await?;
        work(&started).await?.complete(Outcome::Completed).await?;
        started.close().await?;
    }
    sqlx::query("UPDATE jobs.worker_version SET present_until = now() WHERE version = 'v1'").execute(&pool).await?;
    schema.maintain(&pool).await?;
    let (newer, older) = (worker("v2"), worker("v1"));
    let returned = timeout(Duration::from_millis(500), older.poll(1)).await;
    assert!(returned.is_err(), "{returned:?} before any job was sent");
    schema.send(&pool, ORDERS, &NewJob::new(&"new")?).await?;
    let hijacked = timeout(Duration::from_millis(500), older.poll(1)).await;
    assert!(hijacked.is_err(), "{hijacked:?} went to the version that came back");
    assert_eq!(work(&newer).await?.envelope().decode::<&str>()?, "new");
    server.drop_database(&pool).await?;
    Ok(())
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
    let [produces, works] = [Schema::PRODUCER, Schema::WORKER];
    grant_schema(&mut *pool.acquire().await?, "jobs", "tests", (&BTreeMap::from([(sender.as_str(), produces), (worker.as_str(), works)]), &[])).await?;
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
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let events = stream("events", StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None });
    let pool = installed(&server, "retention", &[local(ORDERS), local("idle"), events, remote("mail")]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let worker = jobs.queue(ORDERS.to_owned(), WorkerConfig::default());
    for (number, outcome) in [Some(Outcome::Completed), Some(Outcome::Failed { reason: None }), None].into_iter().enumerate() {
        schema.send(&pool, ORDERS, &NewJob::new(&number)?).await?;
        let held = work(&worker).await?;
        held.step("charge", async || Ok::<_, JobsError>(number)).await?;
        if let Some(outcome) = outcome {
            held.complete(outcome).await?;
        }
    }
    for queue in [ORDERS, "idle"] {
        schema.signal(&pool, queue, "paid", &1).await?;
    }
    let order = NewJob::new(&"payment")?.with_key("order-7".to_owned());
    let submitted = schema.send(&pool, "events", &order).await?;
    let failure = format!("charge outcome unknown for {submitted}");
    sqlx::query("CREATE TABLE charge (key uuid PRIMARY KEY, receipt uuid NOT NULL DEFAULT uuidv7())").execute(&pool).await?;
    let reader = jobs.stream("events".to_owned(), "payments".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let (stop, payment) = (CancellationToken::new(), Cell::new(None));
    let run = reader.run(NonZero::<u16>::MIN, stop.cancelled(), async |delivery| {
        let lookup = async |key: Uuid, _: Option<&str>| {
            let receipt = sqlx::query_scalar("SELECT receipt::text FROM charge WHERE key = $1").bind(key).fetch_optional(&pool).await?;
            Ok(receipt.map_or(EffectOutcome::Absent, |receipt| EffectOutcome::Applied { result: (), receipt: Some(receipt) }))
        };
        let dispatch = async |key| {
            let receipt = sqlx::query_scalar("INSERT INTO charge (key) VALUES ($1) RETURNING receipt::text").bind(key).fetch_one(&pool).await?;
            Ok::<_, sqlx::Error>(EffectOutcome::Unknown { receipt: Some(receipt) })
        };
        let result = delivery.step_external("charge", lookup, dispatch).await;
        payment.set(Some((delivery.envelope().lease.id, result)));
        stop.cancel();
        Outcome::Retry { delay: None, reason: Some(failure.clone()) }
    });
    timeout(Duration::from_secs(30), run).await??;
    let (payment, reported) = payment.into_inner().ok_or("the stream reader did not handle the payment")?;
    let (key, receipt) = match reported {
        Err(StepError::Worker(JobsError::ExternalUnknown { key, receipt: Some(receipt), source: None })) => Ok((key, receipt)),
        other => Err(format!("expected an unresolved payment with a saved receipt, got {other:?}")),
    }?;
    assert!(schema.cancel(&pool, "events", payment).await?);
    schema.send(&pool, "events", &NewJob::new(&1)?).await?;
    schema.send(&pool, "mail", &NewJob::new(&1)?).await?;
    while schema.statistics(&pool).await?.outboxes.is_empty() || sqlx::query_scalar("SELECT EXISTS (SELECT FROM jobs.stream_buffer)").fetch_one(&pool).await? {
        schema.maintain(&pool).await?;
    }
    sqlx::raw_sql(AssertSqlSafe(format!(
        "UPDATE jobs.job SET finished_at = now() - interval '7 days' - interval '{beyond}' WHERE finished_at IS NOT NULL;
         UPDATE jobs.job SET enqueued_at = now() - interval '30 days';
         UPDATE jobs.signal SET sent_at = now() - interval '8 days', expires_at = now() - interval '{beyond}';
         UPDATE jobs.stream_record SET sent_at = now() - interval '7 days' - interval '{beyond}';
         UPDATE jobs.outbox SET retention = '7 days', acknowledged_at = now() - interval '7 days' - interval '{beyond}';"
    )))
    .execute(&pool)
    .await?;
    let maintain = || until(&pool, "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'");
    maintain().await?;
    let filter = DeadLetterFilter { cause: Some(DeadLetterCause::Cancelled), key: order.key, group: Some("payments".to_owned()), limit: NonZero::<u16>::MIN, .. };
    let cancelled = schema.dead_letters(&pool, "events", filter).await?;
    let [cancelled] = cancelled.as_array().ok_or_else(|| format!("expected the cancelled payment after maintenance, got {cancelled:?}"))?;
    assert_eq!((cancelled.id, cancelled.decode::<&str>()?, cancelled.failure.as_ref()), (payment, "payment", Some(&failure)));
    assert_matches!(cancelled.pending_effects.as_slice(), [effect] if (effect.key, effect.name.as_str(), effect.receipt.as_deref()) == (key, "charge", Some(receipt.as_str())));
    assert_eq!(schema.replay(&pool, "events", cancelled.id, cancelled.finished).await?, Replay::Unavailable);
    assert!(schema.release_dead(&pool, "events", cancelled.id, cancelled.finished).await?);
    maintain().await?;
    assert_eq!(schema.delete_group(&pool, "events", "payments").await?, GroupChange::HeldDeadLetters);
    assert!(schema.discard_dead(&pool, "events", cancelled.id, cancelled.finished).await?);
    let letters = schema.dead_letters(&pool, ORDERS, NonZero::<u16>::MAX).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure after maintenance, got {letters:?}"))?;
    assert_eq!((letter.cause, letter.decode::<usize>()?, letter.released_at), (DeadLetterCause::Failed, 1, None));
    let observed = async || {
        let failures = RefCell::new(Vec::new());
        let read = async |page: &[DeadLetterEvent]| {
            failures.borrow_mut().extend(page.iter().map(|event| (event.queue.clone(), event.id, event.finished, event.cause, event.released_at.is_some())));
            Ok::<_, !>(BTreeSet::new())
        };
        let Ok(()) = schema.release_dead_letters(&mut *pool.acquire().await?, NonZero::<u16>::MAX, read).await?;
        Ok::<_, JobsError>(failures.into_inner())
    };
    let declined = |is_released| (ORDERS.to_owned(), letter.id, letter.finished, letter.cause, is_released);
    assert_eq!(observed().await?, [declined(false)]);
    assert_eq!(schema.replay(&pool, ORDERS, letter.id, letter.enqueued).await?, Replay::Unavailable);
    assert!(!schema.discard_dead(&pool, ORDERS, letter.id, letter.enqueued).await?);
    let release = |finished| schema.release_dead(&pool, ORDERS, letter.id, finished);
    assert_eq!([release(letter.enqueued).await?, release(letter.finished).await?, release(letter.finished).await?], [false, true, false], "only the observed failure can be released, once");
    assert_eq!(observed().await?, if kept > 0 { vec![declined(true)] } else { Vec::new() });
    maintain().await?;
    let finished = sqlx::query_scalar::<_, i64>(
        "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NOT NULL) + (SELECT count(*) FROM jobs.signal WHERE queue = 'idle') + (SELECT count(*) FROM jobs.stream_record) + (SELECT \
            count(*) FROM jobs.outbox)",
    );
    assert_eq!(finished.fetch_one(&pool).await?, kept, "a done and a dead job, a signal, two records and a delivered message, {beyond} past their windows");
    assert_eq!(schema.discard_dead(&pool, ORDERS, letter.id, letter.finished).await?, kept > 0, "only retained failures can be discarded");
    assert_matches!(schema.status(&pool, ORDERS, letter.id).await?, None);
    let unfinished = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NULL), (SELECT count(*) FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.finished_at IS NULL), (SELECT \
            count(*) FROM jobs.signal WHERE queue = $1)",
    );
    assert_eq!(unfinished.bind(ORDERS).fetch_one(&pool).await?, (1, 1, 1), "the unfinished job, its step, and the signal it may still wait for");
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
            let id = schema.send(&pool, queue, &NewJob::new(&number)?).await?;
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
        schema.send(&pool, ORDERS, &NewJob::new(&number)?).await?;
        work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
    }
    worker.close().await?;
    let letters = schema.dead_letters(&pool, ORDERS, NonZero::<u16>::MAX).await?;
    let [first, second] = letters.as_array().ok_or_else(|| format!("expected two failures, got {letters:?}"))?;
    let accept = async |events: &[DeadLetterEvent]| {
        schema.replay(&pool, ORDERS, second.id, second.finished).await?;
        Ok::<_, JobsError>(events.iter().map(|event| event.id).collect::<BTreeSet<_>>())
    };
    schema.release_dead_letters(&mut *pool.acquire().await?, NonZero::<u16>::MIN, accept).await??;
    let left = schema.dead_letters(&pool, ORDERS, NonZero::<u16>::MAX).await?;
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
    let job = NewJob::new(&"charge order")?.with_key("order-7".to_owned()).with_key_retention(hold);
    let id = schema.send(&pool, ORDERS, &job).await?;
    let delivery = work(&worker).await?;
    delivery.complete(Outcome::Completed).await?;
    let mut aged = pool.begin().await?;
    sqlx::query("UPDATE jobs.job SET finished_at = finished_at - interval '8 days' WHERE id = $1").bind(id).execute(&mut *aged).await?;
    sqlx::query("UPDATE jobs.key_claim SET expires_at = expires_at - interval '8 days' WHERE job = $1").bind(id).execute(&mut *aged).await?;
    aged.commit().await?;
    until(&pool, "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'").await?;
    let status = schema.status(&pool, ORDERS, id).await?;
    assert_eq!((status, schema.send(&pool, ORDERS, &job).await?), (None, id), "the payload expired and submitting its key returns the old job ID");
    sqlx::query("UPDATE jobs.key_claim SET expires_at = expires_at - interval '7 days' WHERE job = $1").bind(id).execute(&pool).await?;
    let fresh = schema.send(&pool, ORDERS, &job).await?;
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
        schema.send(&pool, "events", &NewJob::new(&number)?).await?;
    }
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let first = work(&reader).await?;
    until(&pool, "NOT EXISTS (SELECT FROM jobs.stream_buffer)").await?;
    schema.define(&pool, &stored(Some(NonZero::<u64>::MIN))).await?;
    while sqlx::query_scalar::<_, i64>("SELECT min(position) FROM jobs.stream_record").fetch_one(&pool).await? < 20 {
        schema.maintain(&pool).await?;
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
    sqlx::query("UPDATE jobs.stream_record SET sent_at = sent_at - interval '1 year'").execute(&pool).await?;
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
    schema.send(&pool, "events", &order).await?;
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
        let filter = DeadLetterFilter { limit: NonZero::<u16>::MIN, key: order.key.clone(), group: Some(group.to_owned()), .. };
        schema.dead_letters(&pool, "events", filter).await
    };
    let matching = letters("mail").await?;
    let [letter] = matching.as_array().ok_or_else(|| format!("expected the failed order, got {matching:?}"))?;
    assert_eq!((letter.id, &letter.key), (id, &order.key));
    assert_matches!(letters("audit").await?.as_slice(), []);
    let seek = schema.seek(&pool, "events", "mail", InitialPosition::Start).await?;
    let delete = schema.delete_group(&pool, "events", "mail").await?;
    assert_eq!([seek, delete], [GroupChange::HeldDeadLetters; 2], "moving the group cannot erase an unreleased failure");
    let refused = schema.replay(&pool, ORDERS, letter.id, letter.finished).await?;
    let replayed = schema.replay(&pool, "events", letter.id, letter.finished).await?;
    assert_eq!((refused, replayed), (Replay::Unavailable, Replay::Queued), "only the stream can replay its dead letter");
    let again = work(&reader).await?;
    assert_eq!((again.envelope().lease.id, again.envelope().position), (id, Some(0)), "the dead letter replayed behind its reader");
    let stats = schema.statistics_for(&pool, "events").await?;
    assert_matches!(stats.queues.as_slice(), []);
    assert_matches!(stats.consumer_groups.as_slice(), [group] if (group.position, group.oldest_unfinished, group.blocked, group.lag) == (4, Some(0), true, 3));
    let next = sqlx::query_scalar::<_, i64>("SELECT l.position FROM jobs.lease('events', ARRAY[uuidv7()], 5, '1 min', NULL, 'mail', true) l").fetch_optional(&pool).await?;
    assert_eq!(next, None, "the reader cannot advance past its lookahead limit");
    again.complete(Outcome::Completed).await?;
    assert_eq!(work(&reader).await?.envelope().position, Some(4), "the next record once the replayed one ended");
    Ok(server.drop_database(&pool).await?)
}

#[tokio::test]
async fn a_replayed_record_waits_for_the_later_one_of_its_key_that_runs() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let schema = Schema::default();
    let pool = installed(&server, "beside", &[stream("events", StreamStorage::default())]).await?;
    let reader = Postgres::new(pool.clone(), schema.clone()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    for change in ["placed", "paid", "sent"] {
        schema.send(&pool, "events", &NewJob::new(&change)?.with_key("order-7".to_owned())).await?;
    }
    work(&reader).await?.complete(Outcome::Failed { reason: None }).await?;
    let running = work(&reader).await?;
    let letters = schema.dead_letters(&pool, "events", NonZero::<u16>::MAX).await?;
    let [placed] = letters.as_array().ok_or_else(|| format!("expected one failure, got {letters:?}"))?;
    assert_eq!(schema.replay(&pool, "events", placed.id, placed.finished).await?, Replay::Queued);
    let beside = timeout(Duration::from_millis(500), reader.poll(1)).await;
    assert!(beside.is_err(), "{beside:?} beside {:?}", running.envelope());
    running.complete(Outcome::Completed).await?;
    for change in ["placed", "sent"] {
        let next = work(&reader).await?;
        assert_eq!(next.envelope().decode::<&str>()?, change, "the replayed record, then the one behind both");
        next.complete(Outcome::Completed).await?;
    }
    server.drop_database(&pool).await?;
    Ok(())
}

#[tokio::test]
async fn a_new_group_begins_at_the_first_record_though_it_opens_while_that_one_is_being_stored() -> Result<(), Box<dyn Error>> {
    const HOLD: &str = "DO $$ BEGIN EXECUTE format('LOCK TABLE %s IN ACCESS EXCLUSIVE MODE', (SELECT relation FROM jobs.stream_partition WHERE stream = 'other')); END $$";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let small = |name| stream(name, StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes: None });
    let pool = installed(&server, "opening", &[small("events"), small("other")]).await?;
    let job = NewJob::new(&1)?;
    schema.send(&pool, "other", &job).await?;
    schema.maintain(&pool).await?;
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
    let mut storing = pool.begin().await?;
    let storer = pid(&mut storing).await?;
    sqlx::raw_sql(HOLD).execute(&mut *storing).await?;
    schema.maintain(&mut *storing).await?;
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let opened = {
        let mut opening = pin!(work(&reader));
        tokio::select! {
            early = &mut opening => return Err(format!("{early:?} before the records were stored").into()),
            waiting = until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE query LIKE '%jobs.lease(%' AND {storer} = ANY(pg_blocking_pids(pid)))")) => waiting?,
        }
        storing.commit().await?;
        schema.send(&pool, "events", &job).await?;
        opening.await?
    };
    let dropped = schema.statistics(&pool).await?.consumer_groups.iter().map(|group| group.dropped).sum::<u64>();
    assert_eq!((opened.envelope().position, dropped), (Some(0), 0), "the first position a new group reads, and what it counts as dropped");
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[tokio::test]
async fn records_stored_between_the_plan_and_the_snapshot_of_a_statement_are_neither_passed_over_nor_deleted(
    #[values(Planned::GroupAtTheEnd, Planned::Retention)] planned: Planned,
) -> Result<(), Box<dyn Error>> {
    const READING: &str = "CREATE OR REPLACE FUNCTION jobs.now() RETURNS timestamptz LANGUAGE plpgsql IMMUTABLE AS
        $$ BEGIN PERFORM pg_advisory_xact_lock_shared(1); RETURN clock_timestamp(); END $$";
    const DELETING: &str = "CREATE FUNCTION jobs.planned_at() RETURNS timestamptz LANGUAGE plpgsql IMMUTABLE AS
        $$ BEGIN PERFORM pg_advisory_xact_lock_shared(1); RETURN clock_timestamp(); END $$;
        DO $$ BEGIN EXECUTE replace(replace(pg_get_functiondef('jobs.maintain'::regproc), 'statement_timestamp()', 'jobs.planned_at()'), '100ms', '30s'); END $$";
    const FEED: &str = "SELECT jobs.feed_group('events', 'mail', 1, true, NULL)";
    const STORE: &str = "SELECT jobs.append_records('events')";
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "planned", &[stream("events", StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes: None })]).await?;
    let job = NewJob::new(&1)?;
    let (held, statement, first) = match planned {
        Planned::GroupAtTheEnd => (READING, FEED, 10),
        Planned::Retention => (DELETING, "SELECT jobs.maintain()", 0),
    };
    if first > 0 {
        schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
        sqlx::raw_sql("SELECT jobs.append_records('events'), jobs.feed_group('events', 'mail', 1, false, 10)").execute(&pool).await?;
    }
    schema.send_batch(&pool, core::iter::repeat_n(("events", &job), 10)).await?;
    sqlx::raw_sql(held).execute(&pool).await?;
    let (mut storing, mut planning) = (pool.begin().await?, pool.acquire().await?);
    let (storer, planner) = (pid(&mut storing).await?, pid(&mut planning).await?);
    sqlx::query("SELECT pg_advisory_xact_lock(1)").execute(&mut *storing).await?;
    sqlx::query(STORE).execute(&mut *storing).await?;
    {
        let mut running = pin!(sqlx::query(statement).execute(&mut *planning));
        tokio::select! {
            early = &mut running => return Err(format!("{early:?} before the records were stored").into()),
            waiting = until(&pool, format!("{storer} = ANY(pg_blocking_pids({planner}))")) => waiting?,
        }
        storing.commit().await?;
        running.await?
    };
    let read = if matches!(planned, Planned::Retention) {
        Vec::new()
    } else {
        sqlx::query(FEED).execute(&pool).await?;
        (first..first + 10).collect::<Vec<_>>()
    };
    let left = "SELECT ARRAY(SELECT stream_position FROM jobs.job ORDER BY 1), (SELECT count(*) FROM jobs.stream_record), (SELECT coalesce(sum(dropped_records), 0)::bigint FROM jobs.consumer_group)";
    assert_eq!(sqlx::query_as::<_, (Vec<i64>, i64, i64)>(left).fetch_one(&pool).await?, (read, first + 10, 0), "positions read, records kept and records counted as dropped");
    Ok(server.drop_database(&pool).await?)
}

// --- [BATCHES]

#[tokio::test]
async fn a_batch_of_large_messages_stays_within_the_memory_of_one_operation() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (SharedServer::of_this_run()?, Schema::default());
    let pool = installed(&server, "batches", &[local(ORDERS), remote("mail")]).await?;
    let large = NewJob::new(&"a".repeat(100_000))?;
    schema.send_batch(&pool, (0..200).map(|number| (if number % 2 == 0 { ORDERS } else { "mail" }, &large))).await?;
    let sizes = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT (SELECT sum(octet_length(payload::text)) FROM jobs.lease('orders', ARRAY(SELECT uuidv7() FROM generate_series(1, 100)), 5, '1 min', NULL)),
                (SELECT octet_length(batch::text) FROM jobs.queue q CROSS JOIN LATERAL jobs.next_batch(
                    json_build_object('routes', json_build_object(q.name, q.route)), '{}')
                 WHERE q.name = 'mail')::bigint,
                pg_size_bytes(current_setting('work_mem'))",
    );
    let (leased, relayed, most) = sizes.fetch_one(&pool).await?;
    assert!((100_000..=most).contains(&leased) && (100_000..=most + 4_096).contains(&relayed), "{leased} bytes leased and {relayed} relayed at once, where an operation may take {most}");
    Ok(server.drop_database(&pool).await?)
}
