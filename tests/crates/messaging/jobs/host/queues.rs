use core::{assert_matches, cell::RefCell, error::Error, num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, types::Json};
use uuid::Uuid;
use zirbana_jobs::postgres::schema::{Contents, QueueDefinition, Schema, StreamStorage};
use zirbana_jobs::postgres::{Backlog, DeadLetterEvent};
use zirbana_jobs::{Cron, DeadLetterCause, ErrorCode, JobStatus, JobsError, NewJob, Occurrence, Outcome, Pause, PositiveDuration, Replay, RetryPolicy, WorkerConfig, WorkerOrigin};
use zirbana_jobs_tests::postgres::{local, relayed_to, remote, stream};
use zirbana_jobs_tests::work;
use zirbana_postgres_tests::{PASSWORD, sqlstate, until};

use super::{EVENTS, Jobs, MAIL, ORDERS, code, events};
use crate::seconds;

// --- [FIXTURES] ------------------------------------------------------------------------

const DAY: u64 = 86_400;

async fn leased(jobs: &Jobs, worker: Option<(&str, &WorkerOrigin)>) -> Result<Option<Uuid>, sqlx::Error> {
    let lease = sqlx::query_scalar("SELECT id FROM jobs.lease($1, ARRAY[uuidv7()], 5, '1 min', $2, process => $3, release => $4)").bind(ORDERS).bind(worker.map(|(version, _)| version));
    lease.bind(worker.map(|(_, origin)| origin.process.as_str())).bind(worker.map(|(_, origin)| origin.release.as_str())).fetch_optional(jobs.pool()).await
}

fn nightly() -> Result<WorkerConfig, Box<dyn Error>> { Ok(WorkerConfig { schedules: vec!["0 3 * * *".parse::<Cron>()?.into()], ..WorkerConfig::default() }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PURPOSE]

#[rstest]
#[case::beside_a_send(local(ORDERS), stream(ORDERS, StreamStorage::default()), "COMMIT", Some(ErrorCode::WrongQueueKind))]
#[case::beside_a_send_that_rolls_back(local(ORDERS), stream(ORDERS, StreamStorage::default()), "ROLLBACK", None)]
#[case::to_another_receiver_it_never_met(remote(ORDERS), relayed_to("main/spare", ORDERS), "COMMIT", None)]
#[tokio::test]
async fn a_queue_changes_its_purpose_once_no_open_send_remains_and_none_it_would_lose(
    #[case] former: QueueDefinition,
    #[case] next: QueueDefinition,
    #[case] ending: &'static str,
    #[case] refusal: Option<ErrorCode>,
) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(slice::from_ref(&former)).await?;
    let mut sending = jobs.pool().begin().await?;
    jobs.orders().typed().send(&mut *sending, &NewJob::new(&1)?).await?;
    let answer = jobs.blocked_by(&mut sending, ending, jobs.schema().define(jobs.pool(), &next)).await?;
    assert_eq!(code(answer), refusal, "{former:?} to {next:?}");
    let defined = jobs.orders().find(jobs.pool()).await?.map(|queue| queue.definition);
    assert_eq!(defined, Some(refusal.map_or(next, |_| former)), "the definition afterwards");
    Ok(())
}

#[rstest]
#[case::a_dead_letter("INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at, finished_at, outcome) VALUES (uuidv7(), 'orders', '1', now(), now(), now(), 'failed')", false)]
#[case::a_signal("SELECT jobs.signal('orders', 'paid', '1')", false)]
#[case::the_receipt_of_a_relayed_message("INSERT INTO jobs.inbox (id, origin, queue, outbox_position, digest) VALUES (uuidv7(), uuidv7(), 'orders', 1, '')", false)]
#[case::the_position_of_a_schedule("INSERT INTO jobs.schedule (queue, name, last_scheduled_at) VALUES ('orders', 'nightly', now())", true)]
#[tokio::test]
async fn what_a_queue_still_holds_keeps_its_purpose_and_a_retired_schedule_does_not(#[case] remains: &'static str, #[case] is_released_by_retirement: bool) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    sqlx::query(remains).execute(jobs.pool()).await?;
    let becoming = async || code(jobs.schema().define(jobs.pool(), &remote(ORDERS)).await);
    assert_eq!(becoming().await, Some(ErrorCode::WrongQueueKind), "while the queue is in use");
    assert!(jobs.orders().retire(jobs.pool()).await?, "retiring the queue");
    assert_eq!(becoming().await.is_none(), is_released_by_retirement, "after its retirement");
    Ok(())
}

#[tokio::test]
async fn a_retired_queue_refuses_sends_and_schedules_drains_what_it_took_and_reopens_where_it_was() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let holds_work = async || Ok::<_, JobsError>(jobs.orders().find(jobs.pool()).await?.is_some_and(|queue| queue.holds(Contents::Work)));
    let opening = jobs.worker(nightly()?);
    let due = work(&opening).await?;
    let waiting = jobs.send(ORDERS, 1).await?;
    assert!(jobs.orders().retire(jobs.pool()).await?, "retiring the queue");
    assert_eq!(code(jobs.orders().typed().send(jobs.pool(), &NewJob::new(&2)?).await), Some(ErrorCode::QueueRetired), "a send after retirement");
    sqlx::query("UPDATE jobs.schedule SET last_scheduled_at = last_scheduled_at - interval '1 day'").execute(jobs.pool()).await?;
    assert!(holds_work().await?, "a leased and a waiting job remain");
    due.complete(Outcome::Completed).await?;
    opening.close().await?;
    let draining = jobs.worker(nightly()?);
    until(jobs.pool(), "(SELECT last_scheduled_at > now() - interval '1 day' FROM jobs.schedule)").await?;
    let last = work(&draining).await?;
    assert_eq!(last.envelope().lease.id, waiting, "the job taken before retirement");
    last.complete(Outcome::Completed).await?;
    assert!(!holds_work().await?, "the time that passed while retired sent a job");
    jobs.schema().define(jobs.pool(), &local(ORDERS)).await?;
    let marker = jobs.send(ORDERS, 3).await?;
    assert_eq!(work(&jobs.worker(nightly()?)).await?.envelope().lease.id, marker, "the schedule goes on from its last time");
    Ok(())
}

#[tokio::test]
async fn a_pause_waits_for_the_lease_under_way_and_lets_none_follow_until_the_queue_resumes() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let pause = async |paused: bool| jobs.orders().pause(jobs.pool(), paused).await;
    jobs.send_all(ORDERS, 0..2).await?;
    let mut leasing = jobs.pool().begin().await?;
    let taken = sqlx::query_scalar::<_, Uuid>("SELECT id FROM jobs.lease($1, ARRAY[uuidv7()], 5, '1 min', NULL)").bind(ORDERS).fetch_one(&mut *leasing).await?;
    let beside = async {
        until(jobs.pool(), "EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))").await?;
        let next = leased(&jobs, None).await?;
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
    assert_eq!([next, leased(&jobs, None).await?], [None; 2], "leases beside the pause that waits and after it");
    assert!(pause(false).await?, "resuming");
    assert_eq!(code(jobs.schema().queue("unknown").pause(jobs.pool(), false).await), Some(ErrorCode::UnknownQueue), "resuming a queue this database lacks");
    let resumed = [leased(&jobs, None).await?, leased(&jobs, None).await?];
    assert!(!resumed.contains(&Some(taken)) && resumed.contains(&Some(sent)), "{resumed:?} once the queue goes on, where {taken} was under way and {sent} came during the pause");
    Ok(())
}

// --- [ACCESS]

#[tokio::test]
async fn a_sender_reaches_the_queues_that_admit_it_and_a_worker_everything_but_the_schema_itself() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[]).await?;
    let (server, [sender, worker]) = (&jobs.database.server, ["sender", "worker"].map(|role| format!("{}_{role}", jobs.database.name)));
    for queue in [QueueDefinition { senders: vec![sender.clone()], ..local("open") }, local("private"), remote("elsewhere")] {
        jobs.schema().define(jobs.pool(), &queue).await?;
    }
    for role in [&sender, &worker] {
        server.administer(format!("CREATE ROLE {role} LOGIN PASSWORD '{PASSWORD}'")).await?;
    }
    jobs.database.execute("GRANT USAGE ON SCHEMA jobs TO PUBLIC; GRANT ALL ON ALL TABLES IN SCHEMA jobs TO PUBLIC; GRANT EXECUTE ON ALL ROUTINES IN SCHEMA jobs TO PUBLIC").await?;
    let grants = BTreeMap::from([(sender.as_str(), Schema::PRODUCER), (worker.as_str(), Schema::WORKER)]);
    server.server("tests").grant_schema(&mut *jobs.pool().acquire().await?, "jobs", &grants).await?;
    let mut answers = Vec::new();
    for role in [&sender, &worker] {
        let mut connection = jobs.database.login(role).await?;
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
#[case::just_inside("-1 hour", 6)]
#[case::just_past("1 hour", 0)]
#[tokio::test]
async fn finished_work_goes_once_its_window_has_passed_and_unfinished_work_keeps_its_steps_and_signals(#[case] beyond: &str, #[case] kept: i64) -> Result<(), Box<dyn Error>> {
    const FINISHED: &str = "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NOT NULL) + (SELECT count(*) FROM jobs.signal WHERE queue = 'idle')
        + (SELECT count(*) FROM jobs.stream_record) + (SELECT count(*) FROM jobs.outbox)";
    const UNFINISHED: &str =
        "SELECT (SELECT count(*) FROM jobs.job WHERE finished_at IS NULL), (SELECT count(*) FROM jobs.workflow_step s JOIN jobs.job j ON j.id = s.job WHERE j.finished_at IS NULL),
        (SELECT count(*) FROM jobs.signal WHERE queue = 'orders')";
    let jobs = Jobs::of(&[local(ORDERS), local("idle"), events(), remote(MAIL)]).await?;
    let worker = jobs.worker(WorkerConfig::default());
    for (number, outcome) in [Some(Outcome::Completed), Some(Outcome::Failed { reason: None }), None].into_iter().enumerate() {
        jobs.send(ORDERS, number).await?;
        let mut delivery = work(&worker).await?;
        delivery.step("charge", async |_| Ok::<_, JobsError>(number)).await?;
        if let Some(outcome) = outcome {
            delivery.complete(outcome).await?;
        }
    }
    for queue in [ORDERS, "idle"] {
        jobs.schema().queue(queue).signal(jobs.pool(), "paid", &1).await?;
    }
    jobs.send_all(EVENTS, 0..2).await?;
    jobs.send(MAIL, 1).await?;
    let aging = format!(
        "SELECT jobs.append_records('events');
         UPDATE jobs.job SET finished_at = now() - interval '7 days' - interval '{beyond}' WHERE finished_at IS NOT NULL;
         UPDATE jobs.job SET enqueued_at = now() - interval '30 days';
         UPDATE jobs.signal SET sent_at = now() - interval '8 days', expires_at = now() - interval '{beyond}';
         UPDATE jobs.stream_record SET sent_at = now() - interval '7 days' - interval '{beyond}';
         UPDATE jobs.stream_partition SET newest_sent_at = now() - interval '7 days' - interval '{beyond}';
         UPDATE jobs.queue SET retention = '7 days' WHERE name = 'mail';
         UPDATE jobs.outbox SET acknowledged_at = now() - interval '7 days' - interval '{beyond}';"
    );
    jobs.database.execute(aging).await?;
    jobs.maintained().await?;
    let letters = jobs.orders().dead_letters(jobs.pool(), NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected one failure after maintenance, got {letters:?}"))?;
    let earlier: Occurrence = format!("{}/{}", letter.enqueued, letter.id).parse()?;
    let release = |occurrence| jobs.orders().release_dead(jobs.pool(), occurrence);
    let released = [release(earlier).await?, release(letter.occurrence()).await?, release(letter.occurrence()).await?];
    assert_eq!(released, [false, true, false], "only the observed failure can be released, once");
    jobs.maintained().await?;
    jobs.schema().retire_partitions(&mut *jobs.pool().acquire().await?).await?;
    assert_eq!(jobs.database.value::<i64>(FINISHED).await?, kept, "a done and a dead job, a signal, two records and a delivered message, {beyond} past their windows");
    assert_eq!(sqlx::query_as::<_, (i64, i64, i64)>(UNFINISHED).fetch_one(jobs.pool()).await?, (1, 1, 1), "the unfinished job, its step, and the signal it may still wait for");
    Ok(())
}

#[tokio::test]
async fn a_dead_letter_scan_sees_each_failure_once_and_releases_what_it_is_told_to_beside_a_replay() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), local(MAIL)]).await?;
    let mut failed = Vec::new();
    for queue in [MAIL, ORDERS] {
        let worker = jobs.postgres.queue(queue.to_owned(), WorkerConfig::default());
        for number in 0..2 {
            failed.push(jobs.send(queue, number).await?);
            work(&worker).await?.complete(Outcome::Failed { reason: None }).await?;
        }
    }
    sqlx::query("UPDATE jobs.job SET finished_at = now()").execute(jobs.pool()).await?;
    let letters = jobs.orders().dead_letters(jobs.pool(), NonZero::<u16>::MAX.into()).await?;
    let replayed = letters.last().ok_or("no failure in the second queue")?.occurrence();
    let scan = async |accepted: BTreeSet<Uuid>, replayed: Option<Occurrence>| {
        let found = RefCell::new(Vec::new());
        let accept = async |events: &[DeadLetterEvent]| {
            if let Some(letter) = replayed {
                jobs.orders().replay(jobs.pool(), letter).await?;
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
    const AGED: &str = "UPDATE jobs.job SET finished_at = finished_at - interval '8 days'; UPDATE jobs.key_claim SET expires_at = expires_at - interval '8 days'";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let worker = jobs.worker(WorkerConfig::default());
    let job = NewJob::new(&"charge")?.with_retained_key("order-7".to_owned(), seconds(14 * DAY));
    let submit = async || jobs.orders().typed().send(jobs.pool(), &job).await;
    let id = submit().await?;
    work(&worker).await?.complete(Outcome::Completed).await?;
    jobs.database.execute(AGED).await?;
    jobs.maintained().await?;
    assert_eq!((jobs.orders().status(jobs.pool(), id).await?, submit().await?), (None, id), "the payload expired, and its key still answers with the finished job");
    jobs.database.execute(AGED).await?;
    let fresh = submit().await?;
    assert_ne!(fresh, id, "a submit after the window");
    assert_eq!(work(&worker).await?.envelope().lease.id, fresh, "the new charge is handed over");
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::on_a_paused_queue("UPDATE jobs.queue SET paused = true")]
#[case::behind_a_delay("UPDATE jobs.job SET visible_at = deadline + interval '1 hour'")]
#[case::for_a_version_without_a_worker("UPDATE jobs.job SET run_version = 'v0', routed = true")]
#[tokio::test]
async fn a_job_past_its_deadline_ends_where_no_worker_looks_and_a_replay_starts_the_same_length_again(#[case] waits: &'static str) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, orders) = (jobs.pool(), jobs.orders());
    let keyed = |number: u32| NewJob::new(&number).map(|job| job.with_key("order-7".to_owned()));
    let id = orders.typed().send(pool, &keyed(1)?.with_deadline(seconds(300))).await?;
    sqlx::query(waits).execute(pool).await?;
    jobs.maintained().await?;
    assert_eq!(orders.status(pool, id).await?, Some(JobStatus::Pending { leased: false }), "before the deadline");
    sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + interval '5 minutes'").execute(pool).await?;
    jobs.maintained().await?;
    let letters = orders.dead_letters(pool, NonZero::<u16>::MAX.into()).await?;
    let [letter] = letters.as_array().ok_or_else(|| format!("expected the expired job, got {letters:?}"))?;
    assert_eq!((letter.id, letter.cause), (id, DeadLetterCause::Expired));
    let next = orders.typed().send(pool, &keyed(2)?).await?;
    assert_ne!(next, id, "its key is free");
    assert!(orders.cancel(pool, next).await?);
    assert_eq!(orders.replay(pool, letter.occurrence()).await?, Replay::Queued);
    let remaining = sqlx::query_scalar::<_, bool>("SELECT deadline - jobs.now() BETWEEN interval '4 minutes' AND interval '5 minutes' FROM jobs.job WHERE id = $1").bind(id);
    assert!(remaining.fetch_one(pool).await?, "the time a replayed job has left");
    Ok(())
}

#[rstest]
#[case::past_it(5, DeadLetterCause::Expired)]
#[case::before_it(4, DeadLetterCause::Attempts)]
#[tokio::test]
async fn the_last_attempt_of_a_job_leaves_the_cause_that_its_deadline_gives_by_the_clock_of_the_store(#[case] minutes: u64, #[case] cause: DeadLetterCause) -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let config = WorkerConfig { lease: seconds(DAY), retry: RetryPolicy { attempts: NonZero::<u32>::MIN, ..RetryPolicy::default() }, ..WorkerConfig::default() };
    let worker = jobs.worker(config);
    let id = jobs.orders().typed().send(jobs.pool(), &NewJob::new(&1)?.with_deadline(seconds(300))).await?;
    let attempt = work(&worker).await?;
    sqlx::query("UPDATE jobs.installation SET clock_offset = clock_offset + $1").bind(Duration::from_mins(minutes)).execute(jobs.pool()).await?;
    attempt.complete(Outcome::Retry { delay: None, reason: Some("card declined".to_owned()) }).await?;
    let letters = jobs.orders().dead_letters(jobs.pool(), NonZero::<u16>::MAX.into()).await?;
    let ended = letters.into_iter().map(|letter| (letter.id, letter.cause, letter.attempt, letter.failure)).collect::<Vec<_>>();
    assert_eq!(ended, [(id, cause, 1, Some("card declined".to_owned()))]);
    Ok(worker.close().await?)
}

// --- [WORKERS]

#[tokio::test]
async fn an_origin_that_leaves_takes_only_what_nobody_else_can_and_keeps_its_mark_over_a_restart() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    let [former, latter] = ["r1", "r2"].map(|release| WorkerOrigin { process: "work".to_owned(), release: release.to_owned() });
    let worker = |version: &str, origin: &WorkerOrigin| {
        jobs.worker(WorkerConfig { version: Some(version.to_owned()), origin: Some(origin.clone()), replica: Some(format!("{}-1", origin.release)), ..WorkerConfig::default() })
    };
    let present = async |count: usize| until(pool, format!("(SELECT count(*) = {count} FROM jobs.worker WHERE present_until > jobs.now())")).await;
    let [leaving, staying] = [Some(("v1", &former)), Some(("v2", &latter))];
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
    let replicas = jobs.orders().statistics(pool).await?.workers.into_iter().map(|worker| (worker.replica, worker.is_leaving)).collect::<BTreeSet<_>>();
    assert_eq!(replicas, BTreeSet::from([(Some("r1-1".to_owned()), true), (Some("r2-1".to_owned()), false)]), "each copy, and whether it leaves");
    assert_eq!([leased(&jobs, staying).await?, leased(&jobs, leaving).await?], [None, Some(run)], "who gets the run that only the leaving origin can finish");
    let fresh = jobs.send(ORDERS, 2).await?;
    assert_eq!([leased(&jobs, leaving).await?, leased(&jobs, staying).await?], [None, Some(fresh)], "who gets a new job beside a worker that stays");
    other.close().await?;
    let last = jobs.send(ORDERS, 3).await?;
    assert_eq!(leased(&jobs, leaving).await?, Some(last), "a new job once nobody else is there");
    let returned = worker("v2", &latter);
    present(2).await?;
    assert_eq!(schema.drain(pool, &[], slice::from_ref(&former)).await?, Vec::new());
    let shared = jobs.send(ORDERS, 4).await?;
    assert_eq!(leased(&jobs, leaving).await?, Some(shared), "a new job after the mark is taken back");
    for worker in [restarted, returned] {
        worker.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn open_work_names_the_last_origin_of_a_suspended_run_after_its_process_was_scaled_to_zero() -> Result<(), Box<dyn Error>> {
    const OTHERS: &str = "INSERT INTO jobs.worker (id, queue, process, release, version, slots, settled, handled, handling, settling, leasing, present_until)
        SELECT uuidv7(), 'orders', process, release, 'v1', 1, 1, '1 s', '{}', '{}', false, jobs.now() + presence::interval
        FROM (VALUES ('work', 'r0', '-1 day'), (NULL, NULL, '1 day')) other (process, release, presence)";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let (pool, schema) = (jobs.pool(), jobs.schema());
    let origin = WorkerOrigin { process: "work".to_owned(), release: "r1".to_owned() };
    let worker = jobs.worker(WorkerConfig { version: Some("v1".to_owned()), origin: Some(origin.clone()), ..WorkerConfig::default() });
    let id = jobs.send(ORDERS, 1).await?;
    assert_matches!(work(&worker).await?.sleep(Duration::from_hours(24 * 30)).await, Err(Pause::Suspended));
    worker.close().await?;
    sqlx::query(OTHERS).execute(pool).await?;
    jobs.maintained().await?;
    let open = schema.open_work(pool).await?;
    let [runs] = open.as_array().ok_or_else(|| format!("expected the runs of one version, got {open:?}"))?;
    assert_eq!((runs.queue.as_str(), runs.version.as_deref(), runs.leased, runs.suspended, runs.waiting), (ORDERS, Some("v1"), 0, 1, 0));
    assert_eq!(runs.origins, slice::from_ref(&origin), "neither a release before it nor a worker without an origin");
    assert_eq!([runs.needs(|worker| *worker == origin), runs.needs(|worker| worker.release == "r2")], [true, false], "whether the runs need this origin, or another one");
    assert!(jobs.orders().cancel(pool, id).await?);
    jobs.maintained().await?;
    assert_eq!(schema.open_work(pool).await?, Vec::new(), "once the run has ended");
    sqlx::query("UPDATE jobs.worker SET present_until = present_until - interval '9 days'").execute(pool).await?;
    jobs.maintained().await?;
    assert_eq!(jobs.database.value::<i64>("SELECT count(*) FROM jobs.worker").await?, 0, "workers a week after the last one ended");
    Ok(())
}

#[tokio::test]
async fn a_backlog_counts_up_to_its_limit_and_knows_the_time_of_an_attempt_without_a_worker() -> Result<(), Box<dyn Error>> {
    const ENDED: &str = "INSERT INTO jobs.worker (id, queue, process, release, version, slots, settled, handled, handling, settling, leasing, present_until)
        SELECT uuidv7(), 'orders', 'work', release, version, 1, settled, handled::interval, '{}', '{}', false, jobs.now() - age::interval
        FROM (VALUES ('r1', 'v1', 10, '100 s', '1 hour'), ('r2', 'v2', 2, '4 s', '1 min'), ('r2', 'v2', 0, '0', '1 s')) ended (release, version, settled, handled, age)";
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let backlog = async || {
        let [queue] = <[Backlog; 1]>::try_from(jobs.schema().backlog(jobs.pool(), const { NonZero::new(3).unwrap() }).await?).map_err(|queues| format!("expected one queue, got {queues:?}"))?;
        Ok::<_, Box<dyn Error>>(queue)
    };
    let empty = backlog().await?;
    assert_eq!((empty.ready, empty.oldest_ready, empty.next_visible, empty.mean_attempt), (0, None, None, None));
    jobs.send_all(ORDERS, 0..5).await?;
    jobs.orders().typed().send(jobs.pool(), &NewJob::new(&5)?.with_delay(PositiveDuration::week())).await?;
    leased(&jobs, None).await?.ok_or("a job to lease")?;
    sqlx::query(ENDED).execute(jobs.pool()).await?;
    jobs.maintained().await?;
    let waiting = backlog().await?;
    assert_eq!((waiting.ready, waiting.leased, waiting.workers.as_slice()), (3, 1, [].as_slice()), "ready jobs up to the limit, and the one leased");
    assert_eq!(waiting.origins, [WorkerOrigin { process: "work".to_owned(), release: "r2".to_owned() }], "who worked the queue last");
    assert!(waiting.oldest_ready.is_some() && waiting.next_visible.is_some_and(|wait| wait.as_hours() > 6 * 24), "{waiting:?}");
    assert_eq!(waiting.mean_attempt.map(|mean| mean.as_millis()), Some(4_666), "two seconds of the newer version and ten of the older, which counts half as much");
    jobs.orders().pause(jobs.pool(), true).await?;
    let paused = backlog().await?;
    assert_eq!((paused.ready, paused.leased), (0, 1), "what a worker could take while the queue is paused");
    Ok(())
}

// --- [LEASES]

#[tokio::test]
async fn an_idle_lease_reads_as_little_over_many_delayed_jobs_as_over_none_and_writes_nothing() -> Result<(), Box<dyn Error>> {
    const FILL: &str =
        "INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at) SELECT uuidv7(), 'orders', '1', now() + interval '1 day' + n * interval '1 ms', now() FROM generate_series(1, 100000) n";
    let jobs = Jobs::of(&[local(ORDERS), local("empty")]).await?;
    jobs.database.execute(FILL).await?;
    jobs.database.execute("VACUUM ANALYZE jobs.job").await?;
    let mut session = jobs.pool().begin().await?;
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
    Ok(())
}

#[tokio::test]
async fn a_job_locked_before_the_clock_was_read_is_found_after_maintenance() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS)]).await?;
    let id = jobs.orders().typed().send(jobs.pool(), &NewJob::new(&1)?.with_delay(seconds(3_600))).await?;
    let mut writing = jobs.pool().begin().await?;
    let earlier = sqlx::query_scalar::<_, String>("SELECT jobs.now()::text FROM jobs.job FOR UPDATE").fetch_one(&mut *writing).await?;
    for _ in 0..2 {
        jobs.maintained().await?;
    }
    sqlx::query("UPDATE jobs.job SET visible_at = $1::timestamptz").bind(earlier).execute(&mut *writing).await?;
    writing.commit().await?;
    jobs.maintained().await?;
    assert_eq!(leased(&jobs, None).await?, Some(id));
    Ok(())
}

#[tokio::test]
async fn a_batch_of_large_messages_stays_within_the_memory_of_one_operation() -> Result<(), Box<dyn Error>> {
    let jobs = Jobs::of(&[local(ORDERS), remote(MAIL)]).await?;
    let large = NewJob::new(&"a".repeat(100_000))?;
    jobs.schema().send_batch(jobs.pool(), [ORDERS, MAIL].into_iter().cycle().take(200).map(|queue| (queue, &large))).await?;
    let sizes = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT (SELECT sum(octet_length(payload::text)) FROM jobs.lease('orders', ARRAY(SELECT uuidv7() FROM generate_series(1, 100)), 5, '1 min', NULL)),
                (SELECT octet_length(batch::text) FROM jobs.queue q CROSS JOIN LATERAL jobs.next_batch(
                    q.destination, json_build_object('routes', json_build_array(json_build_object('queue', q.name, 'route', q.route, 'answer', 'served', 'accepted', 0, 'pruned', 0))))
                 WHERE q.name = 'mail')::bigint,
                pg_size_bytes(current_setting('work_mem'))",
    );
    let (leased, relayed, most) = sizes.fetch_one(jobs.pool()).await?;
    assert!((100_000..=most).contains(&leased) && (100_000..=most + 4_096).contains(&relayed), "{leased} bytes leased and {relayed} relayed at once, where an operation may take {most}");
    Ok(())
}
