use core::{assert_matches, cell::RefCell, error::Error, num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde_json::Value;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, types::Json};
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Contents, QueueDefinition, QueueLocation, QueueStorage, Schema, StreamStorage};
use zirbana_jobs::postgres::{Backlog, DeadLetterEvent, StreamPage};
use zirbana_jobs::{CancellationReason, Cron, DeadLetterCause, ErrorCode, InitialPosition, JobStatus, JobsError, NewJob, Occurrence, Outcome, PositiveDuration, Postgres, WorkerConfig, WorkerOrigin};
use zirbana_jobs_tests::postgres::{Jobs, local, relayed_to, remote, stored, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, SharedServer, sqlstate, unique, until};

use super::{EVENTS, MAIL, ORDERS, code, events};
use crate::seconds;

// --- [VALUES] --------------------------------------------------------------------------

const WAITING: &str =
    "INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at) SELECT uuidv7(), 'orders', '1', now() + interval '1 day' + n * interval '1 ms', now() FROM generate_series(1, $1) n";

const BUFFERED: &str = "INSERT INTO jobs.stream_buffer (id, stream, payload, sent_at, buffered_at) SELECT uuidv7(), 'events', '1', now(), now() FROM generate_series(1, $1) n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn nightly() -> Result<WorkerConfig, Box<dyn Error>> { Ok(WorkerConfig { schedules: vec!["0 3 * * *".parse::<Cron>()?.into()], ..WorkerConfig::default() }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PURPOSE]

#[rstest]
#[case::beside_a_send(local(ORDERS), stream(ORDERS, StreamStorage::default()), "COMMIT", Some(ErrorCode::WrongQueueKind), &["1"])]
#[case::beside_a_send_that_rolls_back(local(ORDERS), stream(ORDERS, StreamStorage::default()), "ROLLBACK", None, &[])]
#[case::to_another_receiver_it_never_met(remote(ORDERS), relayed_to("main/spare", ORDERS), "COMMIT", None, &[])]
#[case::to_a_store_of_its_own(remote(ORDERS), local(ORDERS), "COMMIT", None, &["1"])]
#[tokio::test]
async fn a_queue_changes_its_purpose_once_no_open_send_remains_and_none_it_would_lose(
    #[case] former: QueueDefinition,
    #[case] next: QueueDefinition,
    #[case] ending: &'static str,
    #[case] refusal: Option<ErrorCode>,
    #[case] stored: &[&str],
) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(slice::from_ref(&former)).await?;
    let mut sending = jobs.pool().begin().await?;
    jobs.queue(ORDERS).typed().send(&mut *sending, &NewJob::new(&1)?).await?;
    let answer = jobs.blocked_by(&mut sending, ending, jobs.schema().define(jobs.pool(), &next)).await?;
    assert_eq!(code(answer), refusal, "{former:?} to {next:?}");
    assert_eq!(jobs.payloads(ORDERS).await?, stored, "what workers of this database get");
    let defined = jobs.queue(ORDERS).find(jobs.pool()).await?.map(|queue| queue.definition);
    assert_eq!(defined, Some(refusal.map_or(next, |_| former)), "the definition afterwards");
    Ok(())
}

#[rstest]
#[case::a_dead_letter("INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at, finished_at, outcome) VALUES (uuidv7(), 'orders', '1', now(), now(), now(), 'failed')", false)]
#[case::a_signal("SELECT jobs.signal('orders', 'paid', '1')", false)]
#[case::the_receipt_of_a_relayed_message(
    "WITH sender AS (INSERT INTO jobs.inbox_position (origin, queue) VALUES (uuidv7(), 'orders') RETURNING *)
    INSERT INTO jobs.inbox (id, origin, queue, outbox_position, digest) SELECT uuidv7(), origin, queue, 1, '' FROM sender",
    false
)]
#[case::the_position_of_a_schedule("INSERT INTO jobs.schedule (queue, name, last_scheduled_at) VALUES ('orders', 'nightly', now())", true)]
#[tokio::test]
async fn what_a_queue_still_holds_keeps_its_purpose_and_a_retired_schedule_does_not(#[case] remains: &'static str, #[case] is_released_by_retirement: bool) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    sqlx::query(remains).execute(jobs.pool()).await?;
    let becoming = async || code(jobs.schema().define(jobs.pool(), &remote(ORDERS)).await);
    assert_eq!(becoming().await, Some(ErrorCode::WrongQueueKind), "while the queue is in use");
    assert!(jobs.queue(ORDERS).retire(jobs.pool()).await?, "retiring the queue");
    assert_eq!(becoming().await.is_none(), is_released_by_retirement, "after its retirement");
    Ok(())
}

#[rstest]
#[case::committed("COMMIT", seconds(30 * 24 * 3_600))]
#[case::rolled_back("ROLLBACK", PositiveDuration::week())]
#[tokio::test]
async fn declaring_an_installed_queue_again_changes_it_with_the_transaction_of_the_caller(#[case] ending: &'static str, #[case] retention: PositiveDuration) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let keeping = |retention| QueueDefinition { location: QueueLocation::Local(QueueStorage { retention, ..stored(ORDERS, None).location }), ..local(ORDERS) };
    let longer = keeping(seconds(30 * 24 * 3_600));
    let mut applying = jobs.pool().begin().await?;
    let declared = jobs.schema().declare(&mut applying, None, slice::from_ref(&longer)).await?;
    assert_eq!(declared.get(ORDERS).map(|queue| &queue.definition), Some(&longer), "what the declaration returns");
    sqlx::raw_sql(ending).execute(&mut *applying).await?;
    assert_eq!(jobs.queue(ORDERS).find(jobs.pool()).await?.map(|queue| queue.definition), Some(keeping(retention)), "the queue after {ending}");
    Ok(())
}

#[tokio::test]
async fn a_schema_of_another_name_keeps_its_own_streams_beside_the_first_one() -> Result<(), Box<dyn Error>> {
    let (jobs, billing) = (Jobs::of(&[events()]).await?, Schema::new("billing").ok_or("a schema name")?);
    billing.install(&mut *jobs.pool().acquire().await?).await?;
    billing.define(jobs.pool(), &events()).await?;
    billing.stream(EVENTS).typed().send(jobs.pool(), &NewJob::new(&"kept")?).await?;
    let reader = Postgres::new(jobs.pool().clone(), billing).stream(EVENTS.to_owned(), MAIL.to_owned(), InitialPosition::Start, WorkerConfig::default());
    assert_eq!(work(&reader).await?.envelope().decode::<&str>()?, "kept");
    let start = jobs.stream(EVENTS).cursor(jobs.pool(), InitialPosition::Start).await?;
    let page = jobs.stream(EVENTS).records(jobs.pool(), &start, NonZero::<u16>::MAX).await?;
    assert_matches!(page, StreamPage::Records(records) if records.is_empty(), "in the schema beside it");
    Ok(())
}

#[tokio::test]
async fn a_retired_queue_refuses_sends_and_schedules_drains_what_it_took_and_reopens_where_it_was() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let holds_work = async || Ok::<_, JobsError>(jobs.queue(ORDERS).find(jobs.pool()).await?.is_some_and(|queue| queue.holds(Contents::Work)));
    let opening = jobs.worker(ORDERS, nightly()?);
    let due = work(&opening).await?;
    let waiting = jobs.send(ORDERS, 1).await?;
    assert!(jobs.queue(ORDERS).retire(jobs.pool()).await?, "retiring the queue");
    assert_eq!(code(jobs.queue(ORDERS).typed().send(jobs.pool(), &NewJob::new(&2)?).await), Some(ErrorCode::QueueRetired), "a send after retirement");
    sqlx::query("UPDATE jobs.schedule SET last_scheduled_at = last_scheduled_at - interval '1 day'").execute(jobs.pool()).await?;
    assert!(holds_work().await?, "a leased and a waiting job remain");
    due.complete(Outcome::Completed).await?;
    opening.close().await?;
    let draining = jobs.worker(ORDERS, nightly()?);
    until(jobs.pool(), "(SELECT last_scheduled_at > now() - interval '1 day' FROM jobs.schedule)").await?;
    let last = work(&draining).await?;
    assert_eq!(last.envelope().lease.id, waiting, "the job taken before retirement");
    last.complete(Outcome::Completed).await?;
    assert!(!holds_work().await?, "the time that passed while retired sent a job");
    jobs.schema().define(jobs.pool(), &local(ORDERS)).await?;
    let marker = jobs.send(ORDERS, 3).await?;
    assert_eq!(work(&jobs.worker(ORDERS, nightly()?)).await?.envelope().lease.id, marker, "the schedule goes on from its last time");
    Ok(())
}

#[tokio::test]
async fn a_pause_waits_for_the_lease_under_way_and_lets_none_follow_until_the_queue_resumes() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let pause = async |paused: bool| jobs.queue(ORDERS).pause(jobs.pool(), paused).await;
    let lease = async || Ok::<_, sqlx::Error>(jobs.lease(ORDERS, None, &WorkerConfig::default()).await?.map(|lease| lease.id));
    jobs.send_all(ORDERS, 0..2).await?;
    let mut leasing = jobs.pool().begin().await?;
    let taken = sqlx::query_scalar::<_, Uuid>("SELECT (jobs.lease($1, ARRAY[uuidv7()], 5, '1 min', NULL) #>> '{grants,0,envelope,id}')::uuid").bind(ORDERS).fetch_one(&mut *leasing).await?;
    let beside = async {
        until(jobs.pool(), "EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))").await?;
        let next = lease().await?;
        sqlx::raw_sql("COMMIT").execute(&mut *leasing).await?;
        Ok::<_, Box<dyn Error>>(next)
    };
    let mut pausing = pin!(pause(true));
    let next = tokio::select! {
        early = &mut pausing => return Err(format!("{early:?} while a lease was under way").into()),
        next = beside => next?,
    };
    assert_eq!([pausing.await?, pause(true).await?], [true, false], "pausing twice");
    let sent = jobs.send(ORDERS, 2).await?;
    assert_eq!([next, lease().await?], [None; 2], "leases beside the pause that waits and after it");
    assert!(pause(false).await?, "resuming");
    assert_eq!(code(jobs.queue("unknown").pause(jobs.pool(), false).await), Some(ErrorCode::UnknownQueue), "resuming a queue this database lacks");
    let resumed = [lease().await?, lease().await?];
    assert!(!resumed.contains(&Some(taken)) && resumed.contains(&Some(sent)), "{resumed:?} once the queue goes on, where {taken} was under way and {sent} came during the pause");
    Ok(())
}

// --- [ACCESS]

#[tokio::test]
async fn a_sender_reaches_the_queues_that_admit_it_and_a_worker_everything_but_the_schema_itself() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[]).await?;
    let (server, [sender, worker]) = (SharedServer::of_this_run()?, ["sender", "worker"].map(|role| unique(role).replace('-', "_")));
    for queue in [QueueDefinition { senders: vec![sender.clone()], ..local("open") }, local("private"), remote("elsewhere")] {
        jobs.schema().define(jobs.pool(), &queue).await?;
    }
    for role in [&sender, &worker] {
        server.administer(format!("CREATE ROLE {role} LOGIN PASSWORD '{PASSWORD}'")).await?;
    }
    jobs.execute("GRANT USAGE ON SCHEMA jobs TO PUBLIC; GRANT ALL ON ALL TABLES IN SCHEMA jobs TO PUBLIC; GRANT EXECUTE ON ALL ROUTINES IN SCHEMA jobs TO PUBLIC").await?;
    let grants = BTreeMap::from([(sender.as_str(), Schema::PRODUCER), (worker.as_str(), Schema::WORKER)]);
    server.server("tests").grant_schema(&mut *jobs.pool().acquire().await?, "jobs", &grants).await?;
    let mut answers = Vec::new();
    for role in [&sender, &worker] {
        let mut connection = jobs.login().username(role).connect().await?;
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
            answers.push(sqlstate(sqlx::query(statement).execute(&mut connection).await)?);
        }
        connection.close().await?;
    }
    let refused = Some("42501".to_owned());
    let expected = [[true, true, false, false, false, false, false, false, false], [true, true, true, true, true, true, true, false, false]];
    assert_eq!(answers, expected.concat().into_iter().map(|is_allowed| if is_allowed { None } else { refused.clone() }).collect::<Vec<_>>(), "nine statements of the sender, then of the worker");
    Ok(())
}

// --- [RETENTION]

#[rstest]
#[case::just_inside(Duration::from_hours(7 * 24 - 1), 6)]
#[case::just_past(Duration::from_hours(7 * 24 + 1), 0)]
#[tokio::test]
async fn finished_work_goes_once_its_window_has_passed_and_unfinished_work_keeps_its_steps_and_signals(#[case] age: Duration, #[case] kept: i64) -> Result<(), Box<dyn Error>> {
    const FINISHED: &str = "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NOT NULL) + (SELECT count(*) FROM jobs.signal WHERE queue = 'idle')
        + (SELECT count(*) FROM jobs.stream_record) + (SELECT count(*) FROM jobs.outbox)";
    const UNFINISHED: &str =
        "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NULL), (SELECT count(*) FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.finished_at IS NULL),
        (SELECT count(*) FROM jobs.signal WHERE queue = 'orders')";
    let jobs = Jobs::of(&[local(ORDERS), local("idle"), events(), remote(MAIL)]).await?;
    let worker = jobs.worker(ORDERS, WorkerConfig::default());
    for (number, outcome) in [Some(Outcome::Completed), Some(Outcome::Failed { reason: None }), None].into_iter().enumerate() {
        jobs.send(ORDERS, number).await?;
        let mut delivery = work(&worker).await?;
        delivery.step("charge", async |_| Ok::<_, JobsError>(number)).await?;
        if let Some(outcome) = outcome {
            delivery.complete(outcome).await?;
        }
    }
    for queue in [ORDERS, "idle"] {
        jobs.queue(queue).signal(jobs.pool(), "paid", &1).await?;
    }
    jobs.send_all(EVENTS, 0..2).await?;
    jobs.send(MAIL, 1).await?;
    jobs.execute("SELECT jobs.append_records('events'); UPDATE jobs.queue SET retention = '7 days' WHERE name = 'mail'; UPDATE jobs.outbox SET settled_at = now()").await?;
    jobs.age(age).await?;
    let letters = jobs.queue(ORDERS).dead_letters(jobs.pool(), NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure after maintenance, got {letters:?}"))?;
    let earlier: Occurrence = format!("{}/{}", letter.enqueued, letter.id).parse()?;
    let release = |occurrence| jobs.queue(ORDERS).release_dead(jobs.pool(), occurrence);
    let released = [release(earlier).await?, release(letter.occurrence()).await?, release(letter.occurrence()).await?];
    assert_eq!(released, [false, true, false], "only the observed failure can be released, once");
    jobs.maintained().await?;
    assert_eq!(jobs.value::<i64>(FINISHED).await?, kept, "a done and a dead job, a signal, two records and a delivered message, {age:?} later");
    assert_eq!(sqlx::query_as::<_, (i64, i64, i64)>(UNFINISHED).fetch_one(jobs.pool()).await?, (1, 1, 1), "the unfinished job, its step, and the signal it may still wait for");
    Ok(())
}

#[tokio::test]
async fn a_dead_letter_scan_sees_each_failure_once_and_releases_what_it_is_told_to_beside_a_replay() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), local(MAIL)]).await?;
    let mut failed = Vec::new();
    for queue in [MAIL, ORDERS] {
        let worker = jobs.worker(queue, WorkerConfig::default());
        for number in 0..2 {
            failed.push(jobs.send(queue, number).await?);
            work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        }
    }
    sqlx::query("UPDATE jobs.job SET finished_at = now()").execute(jobs.pool()).await?;
    let letters = jobs.queue(ORDERS).dead_letters(jobs.pool(), NonZero::<u16>::MAX.into()).await?;
    let replayed = letters.last().ok_or("no failure in the second queue")?.occurrence();
    let scan = async |accepted: BTreeSet<Uuid>, replayed: Option<Occurrence>| {
        let found = RefCell::new(Vec::new());
        let accept = async |events: &[DeadLetterEvent]| {
            if let Some(letter) = replayed {
                jobs.queue(ORDERS).replay(jobs.pool(), letter).await?;
            }
            found.borrow_mut().extend(events.iter().map(|event| (event.id, event.released_at.is_some())));
            Ok::<_, JobsError>(accepted.clone())
        };
        jobs.schema().release_dead_letters(&mut *jobs.pool().acquire().await?, NonZero::<u16>::MIN, accept).await??;
        Ok::<_, Box<dyn Error>>(found.into_inner())
    };
    let states = |released: &[bool]| failed.iter().copied().zip(released.iter().copied()).collect::<Vec<_>>();
    assert_eq!(scan(failed.iter().copied().skip(1).take(2).collect(), None).await?, states(&[false; 4]), "each failure once, over pages of one");
    assert_eq!(
        scan(failed.iter().copied().collect(), Some(replayed)).await?,
        states(&[false, true, true]),
        "only the accepted ones are released, and one that an operator replayed is a failure no more"
    );
    assert_eq!(scan(BTreeSet::new(), None).await?, states(&[true; 3]), "what the scan beside the replay released");
    Ok(())
}

#[tokio::test]
async fn a_retained_key_survives_payload_expiry_and_can_be_reused_after_its_window() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let worker = jobs.worker(ORDERS, WorkerConfig::default());
    let job = NewJob::new(&"charge")?.with_retained_key("order-7".to_owned(), seconds(14 * 24 * 3_600));
    let submit = async || jobs.queue(ORDERS).typed().send(jobs.pool(), &job).await;
    let id = submit().await?;
    work(&worker).await?.complete(Outcome::Completed).await?;
    jobs.age(Duration::from_hours(8 * 24)).await?;
    assert_eq!((jobs.queue(ORDERS).status(jobs.pool(), id).await?, submit().await?), (None, id), "the payload expired, and its key still answers with the finished job");
    jobs.age(Duration::from_hours(8 * 24)).await?;
    let fresh = submit().await?;
    assert_ne!(fresh, id, "a submit after the window");
    assert_eq!(work(&worker).await?.envelope().lease.id, fresh, "the new charge is handed over");
    Ok(())
}

// --- [DEADLINES]

#[tokio::test]
async fn a_job_past_its_deadline_ends_though_no_worker_has_its_version_and_frees_its_key() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, orders) = (jobs.pool(), jobs.queue(ORDERS));
    let keyed = |number: u32| NewJob::new(&number).map(|job| job.with_key("order-7".to_owned()));
    let id = orders.typed().send(pool, &keyed(1)?.with_deadline(seconds(300))).await?;
    jobs.execute("UPDATE jobs.job SET run_version = 'v0', routed = true").await?;
    jobs.maintained().await?;
    assert_eq!(orders.status(pool, id).await?, Some(JobStatus::Pending { leased: false }), "before the deadline");
    jobs.age(Duration::from_mins(5)).await?;
    let letters = orders.dead_letters(pool, NonZero::<u16>::MAX.into()).await?;
    assert_eq!(letters.into_iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, DeadLetterCause::Expired)]);
    assert_ne!(orders.typed().send(pool, &keyed(2)?).await?, id, "its key is free");
    Ok(())
}

// --- [WORKERS]

#[tokio::test]
async fn an_origin_that_leaves_takes_only_what_nobody_else_can_and_keeps_its_mark_over_a_restart() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    let [former, latter] = ["r1", "r2"].map(|release| WorkerOrigin { process: "work".to_owned(), release: release.to_owned() });
    let present = async |count: usize| until(pool, format!("(SELECT count(*) = {count} FROM jobs.worker WHERE present_until > jobs.now())")).await;
    let leasing = |version: &str, origin: &WorkerOrigin| WorkerConfig { version: Some(version.to_owned()), origin: Some(origin.clone()), ..WorkerConfig::default() };
    let worker = |version: &str, origin: &WorkerOrigin| jobs.worker(ORDERS, WorkerConfig { replica: Some(format!("{}-1", origin.release)), ..leasing(version, origin) });
    let (leaving, staying) = (leasing("v1", &former), leasing("v2", &latter));
    let leased = async |config: &WorkerConfig| Ok::<_, sqlx::Error>(jobs.lease(ORDERS, None, config).await?.map(|lease| lease.id));
    let first = worker("v1", &former);
    let run = jobs.send(ORDERS, 1).await?;
    let mut started = work(&first).await?;
    started.step("charge", async |_| Ok::<_, JobsError>(1)).await?;
    started.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    first.close().await?;
    let needed = schema.drain(pool, slice::from_ref(&former), &[]).await?;
    assert_eq!(needed.into_iter().map(|runs| runs.origins).collect::<Vec<_>>(), [[former.clone()]], "who has to finish the run that began");
    let restarted = worker("v1", &former);
    let other = worker("v2", &latter);
    present(2).await?;
    let replicas = jobs.queue(ORDERS).statistics(pool).await?.workers.into_iter().map(|worker| (worker.replica, worker.is_leaving)).collect::<BTreeSet<_>>();
    assert_eq!(replicas, BTreeSet::from([(Some("r1-1".to_owned()), true), (Some("r2-1".to_owned()), false)]), "each copy, and whether it leaves");
    assert_eq!([leased(&staying).await?, leased(&leaving).await?], [None, Some(run)], "who gets the run that only the leaving origin can finish");
    let fresh = jobs.send(ORDERS, 2).await?;
    assert_eq!([leased(&leaving).await?, leased(&staying).await?], [None, Some(fresh)], "who gets a new job beside a worker that stays");
    other.close().await?;
    let last = jobs.send(ORDERS, 3).await?;
    assert_eq!(leased(&leaving).await?, Some(last), "a new job once nobody else is there");
    let returned = worker("v2", &latter);
    present(2).await?;
    assert_eq!(schema.drain(pool, &[], slice::from_ref(&former)).await?, Vec::new());
    let shared = jobs.send(ORDERS, 4).await?;
    assert_eq!(leased(&leaving).await?, Some(shared), "a new job after the mark is taken back");
    for worker in [restarted, returned] {
        worker.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn open_work_names_the_last_origin_of_a_suspended_run_after_its_process_was_scaled_to_zero() -> Result<(), Box<dyn Error>> {
    const OTHERS: &str = "INSERT INTO jobs.worker (id, queue, origin, version, report, present_until)
        SELECT uuidv7(), 'orders', origin, 'v1', json_object('settled': 1, 'handled': '1 s'), jobs.now() + presence::interval
        FROM (VALUES (ROW('work', 'r0')::jobs.origin, '-1 day'), (NULL, '1 day')) other (origin, presence)";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    let origin = WorkerOrigin { process: "work".to_owned(), release: "r1".to_owned() };
    let worker = jobs.worker(ORDERS, WorkerConfig { version: Some("v1".to_owned()), origin: Some(origin.clone()), ..WorkerConfig::default() });
    let id = jobs.send(ORDERS, 1).await?;
    assert_matches!(work(&worker).await?.sleep(Duration::from_hours(24 * 30)).await, Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }));
    worker.close().await?;
    sqlx::query(OTHERS).execute(pool).await?;
    jobs.maintained().await?;
    let open = schema.open_work(pool).await?;
    let [runs] = open.as_array().ok_or_else(|| format!("expected the runs of one version, got {open:?}"))?;
    assert_eq!((runs.queue.as_str(), runs.version.as_deref(), runs.leased, runs.suspended, runs.waiting), (ORDERS, Some("v1"), 0, 1, 0));
    assert_eq!(runs.origins, slice::from_ref(&origin), "neither a release before it nor a worker without an origin");
    assert_eq!([runs.needs(|worker| *worker == origin), runs.needs(|worker| worker.release == "r2")], [true, false], "whether the runs need this origin, or another one");
    assert!(jobs.queue(ORDERS).cancel(pool, id).await?);
    jobs.maintained().await?;
    assert_eq!(schema.open_work(pool).await?, Vec::new(), "once the run has ended");
    sqlx::query("UPDATE jobs.worker SET present_until = present_until - interval '9 days'").execute(pool).await?;
    jobs.maintained().await?;
    assert_eq!(jobs.value::<i64>("SELECT count(*) FROM jobs.worker").await?, 0, "workers a week after the last one ended");
    Ok(())
}

#[tokio::test]
async fn a_backlog_counts_up_to_its_limit_and_knows_the_time_of_an_attempt_without_a_worker() -> Result<(), Box<dyn Error>> {
    const ENDED: &str = "INSERT INTO jobs.worker (id, queue, origin, version, report, present_until)
        SELECT uuidv7(), 'orders', ROW('work', release)::jobs.origin, version, json_object('settled': settled, 'handled': handled), jobs.now() - age::interval
        FROM (VALUES ('r1', 'v1', 10, '100 s', '1 hour'), ('r2', 'v2', 2, '4 s', '1 min'), ('r2', 'v2', 0, '0', '1 s')) ended (release, version, settled, handled, age)";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let backlog = async || {
        let [queue] = <[Backlog; 1]>::try_from(jobs.schema().backlog(jobs.pool(), const { NonZero::new(3).unwrap() }).await?).map_err(|queues| format!("expected one queue, got {queues:?}"))?;
        Ok::<_, Box<dyn Error>>(queue)
    };
    let empty = backlog().await?;
    assert_eq!((empty.ready, empty.oldest_ready, empty.next_visible, empty.mean_attempt), (0, None, None, None));
    jobs.send_all(ORDERS, 0..5).await?;
    jobs.queue(ORDERS).typed().send(jobs.pool(), &NewJob::new(&5)?.with_delay(PositiveDuration::week())).await?;
    jobs.lease(ORDERS, None, &WorkerConfig::default()).await?.ok_or("a job to lease")?;
    sqlx::query(ENDED).execute(jobs.pool()).await?;
    jobs.maintained().await?;
    let waiting = backlog().await?;
    assert_eq!((waiting.ready, waiting.leased, waiting.workers.as_slice()), (3, 1, [].as_slice()), "ready jobs up to the limit, and the one leased");
    assert_eq!(waiting.origins, [WorkerOrigin { process: "work".to_owned(), release: "r2".to_owned() }], "who worked the queue last");
    assert!(waiting.oldest_ready.is_some() && waiting.next_visible.is_some_and(|wait| wait.as_hours() > 6 * 24), "{waiting:?}");
    assert_eq!(waiting.mean_attempt.map(|mean| mean.as_millis()), Some(4_666), "two seconds of the newer version and ten of the older, which counts half as much");
    jobs.queue(ORDERS).pause(jobs.pool(), true).await?;
    let paused = backlog().await?;
    assert_eq!((paused.ready, paused.leased), (0, 1), "what a worker could take while the queue is paused");
    Ok(())
}

// --- [LEASES]

#[rstest]
#[case::looking_for_a_job(WAITING, "SELECT FROM jobs.lease('orders', ARRAY[uuidv7()], 5, '1 min', NULL)", false)]
#[case::ending_a_job(WAITING, "SELECT jobs.cancel('orders', uuidv7())", true)]
#[case::storing_records(BUFFERED, "SELECT jobs.append_records('events')", true)]
#[tokio::test]
async fn a_session_that_planned_beside_empty_tables_reads_no_more_beside_a_hundred_thousand_rows(
    #[case] fill: &'static str,
    #[case] question: &'static str,
    #[case] writes: bool,
) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), events()]).await?;
    let mut session = jobs.pool().acquire().await?;
    let mut pages = async || {
        let mut asking = session.begin().await?;
        let Json(plan) = sqlx::query_scalar::<_, Json<Value>>(AssertSqlSafe(format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {question}"))).fetch_one(&mut *asking).await?;
        let has_written = sqlx::query_scalar::<_, bool>("SELECT pg_current_xact_id_if_assigned() IS NOT NULL").fetch_one(&mut *asking).await?;
        asking.rollback().await?;
        let read = ["Shared Hit Blocks", "Shared Read Blocks"].iter().filter_map(|blocks| plan.pointer(&format!("/0/Plan/{blocks}"))?.as_u64()).sum::<u64>();
        Ok::<_, Box<dyn Error>>((read, has_written))
    };
    for _ in 0..6 {
        pages().await?;
    }
    let mut beside = async |rows: i32| {
        sqlx::query(fill).bind(rows).execute(jobs.pool()).await?;
        pages().await?;
        pages().await
    };
    let [(few, _), (many, has_written)] = [beside(1_500).await?, beside(100_000).await?];
    assert!(many <= few + few / 10 + 8, "{question} reads {few} pages beside 1,500 rows and {many} beside a hundred thousand");
    assert_eq!(has_written, writes, "whether {question} took a transaction ID");
    Ok(())
}

#[rstest]
#[case::a_job(ORDERS)]
#[case::a_record(EVENTS)]
#[tokio::test]
async fn what_a_session_sends_while_maintenance_runs_is_found_once_it_commits(#[case] queue: &str) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), events()]).await?;
    let mut sending = jobs.pool().begin().await?;
    jobs.queue(queue).typed().send(&mut *sending, &NewJob::new(&1)?).await?;
    for _ in 0..3 {
        jobs.maintained().await?;
    }
    sending.commit().await?;
    jobs.maintained().await?;
    let worker = if queue == EVENTS { jobs.reader(EVENTS, MAIL) } else { jobs.worker(ORDERS, WorkerConfig::default()) };
    assert_eq!(work(&worker).await?.envelope().decode::<u32>()?, 1);
    Ok(())
}

#[tokio::test]
async fn a_batch_of_large_messages_stays_within_the_memory_of_one_operation() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), remote(MAIL)]).await?;
    let large = NewJob::new(&"a".repeat(100_000))?;
    jobs.schema().send_batch(jobs.pool(), [ORDERS, MAIL].into_iter().cycle().take(200).map(|queue| (queue, &large))).await?;
    let sizes = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT (SELECT sum(octet_length(lease #>> '{envelope,payload}'))
                 FROM json_array_elements(jobs.lease('orders', ARRAY(SELECT uuidv7() FROM generate_series(1, 100)), 5, '1 min', NULL)->'grants') lease),
                (SELECT octet_length(batch::text) FROM jobs.queue q CROSS JOIN LATERAL jobs.next_batch(
                    q.destination, json_build_array(json_build_object('queue', q.name, 'route', q.route, 'answer', 'served', 'accepted', 0, 'pruned', 0)))
                 WHERE q.name = 'mail')::bigint,
                pg_size_bytes(current_setting('work_mem'))",
    );
    let (leased, relayed, most) = sizes.fetch_one(jobs.pool()).await?;
    assert!((100_000..=most).contains(&leased) && (100_000..=most + 4_096).contains(&relayed), "{leased} bytes leased and {relayed} relayed at once, where an operation may take {most}");
    Ok(())
}
