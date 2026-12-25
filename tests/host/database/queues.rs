use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::iproduct;
use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use zirbana_jobs::postgres::schema::{Privileges, QueueDefinition, QueueLocation, RemoteDatabase, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{ErrorCode, InitialPosition, JobsError, NewJob, Outcome, PositiveDuration, Postgres, SignalResult, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_postgres::roles::privileges::{SchemaGrant, grant_schema};

use super::delivery::send;
use super::queue::{installed, local, remote};
use super::server::{sqlstate, until};
use crate::support::shared;

// --- [VALUES] --------------------------------------------------------------------------

const SEND: &str = "SELECT jobs.send($1, '1')";
const SCHEDULE: &str = "SELECT jobs.enqueue_scheduled($1, jobs.now(), true)";
const RELAY: &str = "SELECT jobs.accept_messages(json_build_object('origin', uuidv7(), 'rows', json_build_array(json_build_object(
    'id', uuidv7(), 'queue', $1::text, 'stream', false, 'message', 1, 'headers', '{}'::json, 'sent_at', now(), 'digest', '', 'position', 1))))";
const MAINTAINED: &str = "pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) AND jobs.maintain() >= '0'";

// --- [FIXTURES] ------------------------------------------------------------------------

fn days(count: u64) -> PositiveDuration { PositiveDuration::new(Duration::from_hours(24 * count)).unwrap_or(PositiveDuration::MAX) }

fn kept(name: &str, retention: PositiveDuration, sender: &str) -> QueueDefinition { QueueDefinition { location: QueueLocation::Local { retention, senders: vec![sender.to_owned()] }, ..local(name) } }

fn purposes(name: &str) -> [QueueDefinition; 6] {
    let sent = |app: &str, database: Option<&str>| {
        let database = database.map(|held| RemoteDatabase { instance: "main".to_owned(), name: held.to_owned() });
        QueueDefinition { location: QueueLocation::Remote { destination: RemoteQueue { app: app.to_owned(), database }, senders: vec!["clerk".to_owned()] }, ..local(name) }
    };
    let storage = StreamStorage { partition_size: const { NonZero::new(7).unwrap() }, max_bytes: NonZero::new(9) };
    let stream = QueueDefinition { stream: Some(storage), ..kept(name, days(3), "shop") };
    [kept(name, days(1), "shop"), kept(name, days(2), "clerk"), stream, sent("mail", None), sent("mail", Some("spare")), sent("post", Some("spare"))]
}

fn code<T>(answer: Result<T, JobsError>) -> Option<ErrorCode> { answer.err().and_then(|refusal| refusal.code()) }

async fn pid(connection: &mut PgConnection) -> Result<i32, sqlx::Error> { sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(connection).await }

async fn number(pool: &PgPool, statement: &'static str) -> Result<i64, sqlx::Error> { sqlx::query_scalar(statement).fetch_one(pool).await }

async fn drained(pool: &PgPool, queue: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let (worker, mut taken) = (Postgres::new(pool.clone(), Schema::default()).queue(queue.to_owned(), WorkerConfig::default()), Vec::new());
    while sqlx::query_scalar("SELECT EXISTS (SELECT FROM jobs.job WHERE queue = $1 AND finished_at IS NULL)").bind(queue).fetch_one(pool).await? {
        let held = work(&worker).await?;
        taken.push(held.decode()?);
        worker.complete(held.lease.completion(Outcome::Completed)).await?;
    }
    Ok(taken)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_change_of_a_queue_waits_for_what_is_open_and_a_new_purpose_is_refused_over_what_was_committed() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "purpose", &[]).await?;
    let cycle = (0..6_usize).map(|from| (SEND, from, Some((from + 1) % 6), from != 0));
    let arrivals = ["SELECT jobs.signal($1, 'paid', '1')", SCHEDULE, RELAY].map(|arrival| (arrival, 0, Some(2), true));
    let rows = cycle.chain(arrivals).chain([(SEND, 0, None, false)]).enumerate();
    let changed = stream::iter(iproduct!(rows, ["COMMIT", "ROLLBACK"])).map(async |((row, (arrival, from, to, is_new)), ending)| {
        let name = format!("queue-{row}-{ending}");
        let purpose = |index| purposes(&name).into_iter().nth(index);
        let (held, wanted) = (purpose(from).ok_or("a purpose")?, to.and_then(purpose));
        schema.define(&pool, &held).await?;
        let (mut sending, mut changing) = (pool.acquire().await?, pool.acquire().await?);
        let (sender, changer) = (pid(&mut sending).await?, pid(&mut changing).await?);
        sqlx::query("BEGIN").execute(&mut *sending).await?;
        sqlx::query(arrival).bind(&name).execute(&mut *sending).await?;
        let answer = {
            let mut change = pin!(async {
                match &wanted {
                    Some(wanted) => schema.define(&mut *changing, wanted).await,
                    None => schema.retire(&mut *changing, &name).await.map(drop),
                }
            });
            tokio::select! {
                early = &mut change => return Err(format!("{early:?} beside an open {arrival}").into()),
                waiting = until(&pool, format!("{sender} = ANY(pg_blocking_pids({changer}))")) => waiting?,
            }
            sqlx::query(ending).execute(&mut *sending).await?;
            change.await
        };
        let is_refused = is_new && ending == "COMMIT";
        assert_eq!(code(answer), is_refused.then_some(ErrorCode::WrongQueueKind), "{held:?} to {wanted:?} after {arrival} and {ending}");
        let defined = schema.queues(&pool).await?.into_iter().find(|queue| queue.name == name);
        assert_eq!(defined, if is_refused { Some(held) } else { wanted }, "the definition after {arrival} and {ending}");
        Ok::<_, Box<dyn Error>>(())
    });
    changed.buffer_unordered(3).try_collect::<()>().await?;
    Ok(server.dropped(&pool).await?)
}

#[rstest]
#[case::a_dead_letter("orders", "SELECT jobs.send('orders', '1'); UPDATE jobs.job SET outcome = 'failed', finished_at = now()", false)]
#[case::a_finished_job("orders", "SELECT jobs.send('orders', '1'); UPDATE jobs.job SET outcome = 'done', finished_at = now()", true)]
#[case::a_signal("orders", "SELECT jobs.signal('orders', 'paid', '1')", false)]
#[case::the_position_of_a_schedule("orders", "SELECT jobs.enqueue_scheduled('orders', now(), true); DELETE FROM jobs.job", true)]
#[case::a_receipt("orders", "INSERT INTO jobs.inbox (id, origin, queue, outbox_position, digest) VALUES (uuidv7(), uuidv7(), 'orders', 1, '')", false)]
#[case::a_receipt_elsewhere("mail", "SELECT jobs.send('mail', '1'); UPDATE jobs.outbox SET acknowledged_at = '-infinity'; SELECT jobs.delete_expired()", false)]
#[case::a_record("events", "SELECT jobs.send('events', '1'); SELECT jobs.append_records('events')", false)]
#[case::the_position_of_a_stream("events", "SELECT jobs.send('events', '1'); SELECT jobs.append_records('events'); DELETE FROM jobs.stream_record", true)]
#[tokio::test]
async fn retirement_frees_a_queue_of_all_but_what_is_still_needed(#[case] queue: &str, #[case] held: &'static str, #[case] is_freed: bool) -> Result<(), Box<dyn Error>> {
    let (server, schema, [.., post]) = (shared::postgres().await?, Schema::default(), purposes(queue));
    let pool = installed(&server, "remains", &[local("orders"), QueueDefinition { stream: Some(StreamStorage::default()), ..local("events") }, remote("mail")]).await?;
    sqlx::raw_sql(held).execute(&pool).await?;
    assert_eq!(code(schema.define(&pool, &post).await), Some(ErrorCode::WrongQueueKind), "before retirement");
    assert!(schema.retire(&pool, queue).await?, "retiring {queue}");
    assert_eq!(code(schema.define(&pool, &post).await), (!is_freed).then_some(ErrorCode::WrongQueueKind), "after retirement");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_paused_queue_drains_once_retired_and_reopens_its_schedules_where_they_were_unless_its_purpose_changed() -> Result<(), Box<dyn Error>> {
    let [first, second, third] = ["2026-11-30T03:00:00Z", "2026-12-01T03:00:00Z", "2026-12-02T03:00:00Z"];
    let (server, schema, [.., post]) = (shared::postgres().await?, Schema::default(), purposes("orders"));
    let pool = installed(&server, "retired", &[local("orders"), local("beside")]).await?;
    let schedule = async |queue: &str, due: &str| sqlx::query("SELECT jobs.enqueue_scheduled($1, $2::timestamptz, false)").bind(queue).bind(due).execute(&pool).await;
    assert_eq!([schema.pause(&pool, "orders", true).await?, schema.pause(&pool, "orders", true).await?], [true, false], "pausing twice");
    schedule("beside", second).await?;
    assert_eq!(drained(&pool, "beside").await?, [second], "a schedule of the queue beside a paused one");
    schedule("orders", second).await?;
    send(&pool, "orders", "waiting").await?;
    assert_eq!([schema.retire(&pool, "orders").await?, schema.retire(&pool, "orders").await?], [true, false], "retiring twice");
    assert_eq!(code(schema.send(&pool, "orders", &NewJob::new(&1)?).await), Some(ErrorCode::QueueRetired), "a send after retirement");
    schedule("orders", third).await?;
    assert!(schema.has_worker_work(&pool).await?, "two jobs remain");
    assert_eq!(drained(&pool, "orders").await?, [second, "waiting"], "what it took while paused and before retirement");
    assert!(!schema.has_worker_work(&pool).await?, "nothing remains");
    schema.define(&pool, &local("orders")).await?;
    schedule("orders", third).await?;
    assert_eq!(drained(&pool, "orders").await?, [""; 0], "a time that passed while it was retired");
    for purpose in [&post, &local("orders")] {
        schema.retire(&pool, "orders").await?;
        schema.define(&pool, purpose).await?;
    }
    for (queue, expected) in [("orders", vec![first]), ("beside", Vec::new())] {
        schedule(queue, first).await?;
        assert_eq!(drained(&pool, queue).await?, expected, "an earlier time of {queue} once orders changed its purpose and back");
    }
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_started_run_is_passed_by_the_version_beside_its_own_until_it_is_routed_there() -> Result<(), Box<dyn Error>> {
    let server = shared::postgres().await?;
    let pool = installed(&server, "versions", &[local("orders")]).await?;
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let workers = ["v1", "v2"].map(|version| jobs.queue("orders".to_owned(), WorkerConfig { version: Some(version.to_owned()), ..WorkerConfig::default() }));
    let [older, newer] = &workers;
    for worker in &workers {
        send(&pool, "orders", "opening").await?;
        worker.complete(work(worker).await?.lease.completion(Outcome::Completed)).await?;
    }
    send(&pool, "orders", "run").await?;
    for (holder, other, version) in [(older, newer, "v2"), (newer, older, "v1")] {
        let run = work(holder).await?;
        assert_eq!(run.decode::<&str>()?, "run", "before it was routed to {version}");
        holder.step(&run.lease, "charge", Some(serde_json::value::to_raw_value(&1)?)).await?;
        holder.complete(run.lease.completion(Outcome::Retry { delay: PositiveDuration::new(Duration::from_millis(1)) })).await?;
        until(&pool, "(SELECT visible_at < jobs.now() FROM jobs.job WHERE finished_at IS NULL)").await?;
        send(&pool, "orders", "fresh").await?;
        let taken = work(other).await?;
        assert_eq!(taken.decode::<&str>()?, "fresh", "what {version} takes while the version of the run still works");
        other.complete(taken.lease.completion(Outcome::Completed)).await?;
        jobs.schema().route_to_version(&pool, "orders", version).await?;
    }
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_sender_reaches_the_queues_that_admit_it_and_a_worker_everything_but_the_schema_itself() -> Result<(), Box<dyn Error>> {
    let (server, events) = (shared::postgres().await?, QueueDefinition { stream: Some(StreamStorage::default()), ..local("events") });
    let pool = installed(&server, "access", &[local("private"), remote("elsewhere"), events]).await?;
    let database = pool.connect_options().get_database().unwrap_or_default().to_owned();
    let [sender, worker] = ["sender", "worker"].map(|role| format!("{database}_{role}"));
    Schema::default().define(&pool, &kept("open", days(1), &sender)).await?;
    server.administered(format!("CREATE ROLE {sender} LOGIN PASSWORD '{0}'; CREATE ROLE {worker} LOGIN PASSWORD '{0}'", shared::PASSWORD)).await?;
    let [produces, works] = [Privileges::PRODUCER, Privileges::WORKER].map(|Privileges { tables, sequences, routines }| SchemaGrant { tables, sequences, routines });
    grant_schema(&mut *pool.acquire().await?, "jobs", "tests", (&BTreeMap::from([(sender.as_str(), produces), (worker.as_str(), works)]), &[])).await?;
    let [sending, working] = [&sender, &worker].map(|role| PgPoolOptions::new().max_connections(2).connect_lazy_with(PgConnectOptions::clone(&pool.connect_options()).username(role)));
    for (statement, admitted) in [
        ("SELECT jobs.send('open', '1')", [true, true]),
        ("SELECT jobs.signal('open', 'paid', '1')", [true, true]),
        ("SELECT jobs.send('private', '1')", [false, true]),
        ("SELECT jobs.signal('private', 'paid', '1')", [false, true]),
        ("SELECT jobs.send('elsewhere', '1')", [false, true]),
        ("SELECT jobs.send('events', '1')", [false, true]),
        ("SELECT jobs.maintain()", [false, true]),
        ("SELECT FROM jobs.job", [false, true]),
        ("DROP TABLE jobs.job", [false, false]),
        ("CREATE TABLE jobs.mine ()", [false, false]),
    ] {
        let answers = [sqlstate(sqlx::query(statement).execute(&sending).await)?, sqlstate(sqlx::query(statement).execute(&working).await)?];
        assert_eq!(answers, admitted.map(|is_admitted| (!is_admitted).then(|| "42501".to_owned())), "{statement} of the sender, then of the worker");
    }
    let jobs = Postgres::new(working, Schema::default());
    for consumer in [jobs.queue("open".to_owned(), WorkerConfig::default()), jobs.stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default())] {
        assert_eq!(work(&consumer).await?.decode::<u32>()?, 1, "work of a role that owns no table");
    }
    let borrowing = "SELECT count(*) FROM pg_proc WHERE pronamespace = 'jobs'::regnamespace AND prosecdef AND NOT coalesce(proconfig::text LIKE '%search_path=pg_catalog,%', false)";
    assert_eq!(number(&pool, borrowing).await?, 0, "functions that act as the owner and look names up where their caller says");
    server.dropped(&pool).await?;
    Ok(server.administered(format!("DROP ROLE {sender}; DROP ROLE {worker}")).await?)
}

#[tokio::test]
async fn a_clock_set_back_by_an_hour_delays_no_job_and_no_schedule() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let pool = installed(&server, "clock", &[local("orders")]).await?;
    sqlx::query("UPDATE jobs.installation SET clock_offset = '1 hour'").execute(&pool).await?;
    schema.maintain(&pool).await?;
    schema.maintain(&pool).await?;
    send(&pool, "orders", "before").await?;
    sqlx::query("UPDATE jobs.installation SET clock_offset = '0'").execute(&pool).await?;
    send(&pool, "orders", "after").await?;
    schema.send(&pool, "orders", &NewJob::new(&"delayed")?.with_delay(const { PositiveDuration::new(Duration::from_secs(1)).unwrap() })).await?;
    assert_eq!(BTreeSet::from_iter(drained(&pool, "orders").await?), BTreeSet::from(["after", "before", "delayed"].map(str::to_owned)), "jobs sent on both sides of the change");
    sqlx::query(SCHEDULE).bind("orders").execute(&pool).await?;
    assert_eq!(drained(&pool, "orders").await?.len(), 1, "a time that is due by the clock the jobs follow");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn finished_work_goes_once_its_window_has_passed_and_a_job_that_may_run_again_keeps_its_steps_and_signals() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let [orders, letters, idle, events] = ["orders", "letters", "idle", "events"].map(|name| kept(name, days(2), "shop"));
    let events = QueueDefinition { stream: Some(StreamStorage { partition_size: const { NonZero::new(2).unwrap() }, max_bytes: None }), ..events };
    let pool = installed(&server, "retention", &[orders, letters, idle, events, remote("mail")]).await?;
    for queue in ["orders", "orders", "orders", "letters", "events", "events", "events", "mail", "mail"] {
        send(&pool, queue, "work").await?;
    }
    for queue in ["orders", "letters", "idle"] {
        schema.signal(&pool, queue, "paid", &1).await?;
    }
    let jobs = Postgres::new(pool.clone(), Schema::default());
    let [worker, failing] = ["orders", "letters"].map(|queue| jobs.queue(queue.to_owned(), WorkerConfig::default()));
    let reader = jobs.stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let [done, dead, running] = [work(&worker).await?.lease, work(&worker).await?.lease, work(&worker).await?.lease];
    for lease in [&done, &dead, &running] {
        worker.step(lease, "charge", Some(serde_json::value::to_raw_value(&1)?)).await?;
    }
    for (lease, outcome) in [(done, Outcome::Completed), (dead, Outcome::Failed)] {
        worker.complete(lease.completion(outcome)).await?;
        reader.complete(work(&reader).await?.lease.completion(outcome)).await?;
    }
    let letter = work(&failing).await?;
    sqlx::query("UPDATE jobs.outbox SET acknowledged_at = now() WHERE position = 1").execute(&pool).await?;
    let after = async |hours: u8| {
        let aging = "UPDATE jobs.job SET enqueued_at = enqueued_at - age, finished_at = finished_at - age WHERE queue <> 'idle';
            UPDATE jobs.signal SET sent_at = sent_at - age, expires_at = expires_at - age; UPDATE jobs.outbox SET sent_at = sent_at - age, acknowledged_at = acknowledged_at - age;
            UPDATE jobs.stream_record SET sent_at = sent_at - age";
        sqlx::raw_sql(AssertSqlSafe(aging.replace("- age", &format!("- interval '{hours} hours'")))).execute(&pool).await?;
        until(&pool, MAINTAINED).await?;
        let counted = "SELECT ARRAY[(SELECT count(*) FROM jobs.job WHERE queue = 'orders' AND finished_at IS NOT NULL),
            (SELECT count(*) FROM jobs.job WHERE queue = 'events' AND finished_at IS NOT NULL), (SELECT count(*) FROM jobs.signal),
            (SELECT count(*) FROM jobs.workflow_step), (SELECT count(*) FROM jobs.stream_record), (SELECT count(*) FROM jobs.outbox)]";
        Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, Vec<i64>>(counted).fetch_one(&pool).await?)
    };
    assert_eq!(after(23).await?, [2, 1, 3, 3, 3, 2], "jobs, records that failed, signals, steps, records and messages within a day");
    assert_eq!(after(24).await?, [2, 1, 3, 3, 3, 1], "an hour short of two days, without the message its destination has");
    failing.complete(letter.lease.completion(Outcome::Failed)).await?;
    send(&pool, "idle", "sent once its signal had expired").await?;
    assert_eq!(after(2).await?, [0, 0, 2, 1, 0, 1], "an hour past two days: the signals of a running job and a dead letter, the step of the former and the message nobody took");
    let signal = worker.wait(&running, "paid", days(1)).await?;
    assert_matches!(signal, Some(SignalResult::Signal(payment)) if payment.get() == "1", "for the job that ran throughout");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_stream_past_its_size_drops_its_oldest_full_partitions_and_tells_the_reader_how_many_records_it_missed() -> Result<(), Box<dyn Error>> {
    let (server, schema) = (shared::postgres().await?, Schema::default());
    let stored = |max_bytes| QueueDefinition { stream: Some(StreamStorage { partition_size: const { NonZero::new(10).unwrap() }, max_bytes }), ..local("events") };
    let pool = installed(&server, "size", &[stored(None)]).await?;
    for _ in 0..25 {
        send(&pool, "events", "record").await?;
    }
    let reader = Postgres::new(pool.clone(), Schema::default()).stream("events".to_owned(), "mail".to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(work(&reader).await?.position, Some(0), "the first position");
    until(&pool, MAINTAINED).await?;
    let newest = number(&pool, "SELECT sum(pg_total_relation_size(relation))::bigint FROM jobs.stream_partition WHERE first_position >= 10").await?;
    for (limit, oldest) in [(newest.cast_unsigned(), 10), (1, 20)] {
        schema.define(&pool, &stored(NonZero::new(limit))).await?;
        until(&pool, MAINTAINED).await?;
        assert_eq!(number(&pool, "SELECT min(position) FROM jobs.stream_record").await?, oldest, "the oldest record within {limit} bytes");
    }
    assert_eq!(work(&reader).await?.position, Some(20), "the next position");
    assert_eq!(schema.statistics(&pool).await?.consumer_groups.iter().map(|group| group.dropped).sum::<u64>(), 19, "the records the group never read");
    Ok(server.dropped(&pool).await?)
}

#[tokio::test]
async fn a_batch_stays_within_the_memory_of_one_operation_and_a_message_above_it_goes_alone() -> Result<(), Box<dyn Error>> {
    let (server, large) = (shared::postgres().await?, NewJob::new(&"a".repeat(100_000))?);
    let pool = installed(&server, "batches", &[local("orders"), remote("mail")]).await?;
    Schema::default().send_batch(&pool, iproduct!(0..50, ["orders", "mail"]).map(|(_, queue)| (queue, &large))).await?;
    for (memory, leased, relayed) in [("64kB", 1, 1), ("1MB", 11, 10)] {
        let bounded = PgPoolOptions::new().max_connections(1).connect_lazy_with(PgConnectOptions::clone(&pool.connect_options()).options([("work_mem", memory)]));
        let worker = Postgres::new(bounded.clone(), Schema::default()).queue("orders".to_owned(), WorkerConfig::default());
        drop(worker.poll(50).await?);
        let taken = number(&bounded, r#"SELECT json_array_length(jobs.read_outbox('{"queues":[{"name":"mail","stream":false}]}')->'rows')::bigint"#).await?;
        let held = number(&pool, "SELECT count(*) FROM jobs.job WHERE delivery IS NOT NULL").await?;
        assert_eq!((held, taken), (leased, relayed), "messages of 100 kB leased so far, and relayed at once, with {memory}");
    }
    Ok(server.dropped(&pool).await?)
}
