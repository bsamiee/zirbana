use core::assert_matches;
use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use tokio::runtime::Builder;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_worker::{Answer, Cancel, Code, Lease, Opened, Operation, OperationKind, Outcome, Poll, PositiveDuration, Reason, Reply, Worker, WorkerError};

use crate::cases::{self, Failed, ONE, Opening as _, called, completed, decoded, work};
use crate::{Memory, memory};

// --- [CONSTANTS] -----------------------------------------------------------------------

const NONE: Poll = Poll { slots: 0 };

const EMPTY: &str = r#"{"payload":{}}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn heard(worker: &Worker, poll: Poll, start: Instant) -> Result<(Answer, Duration), Failed> {
    let answer = time::timeout(Duration::from_hours(1), worker.poll(poll)).await.map_err(|Elapsed { .. }| Failed::Setup { reason: "no answer within an hour" })??;
    Ok((answer, start.elapsed()))
}

fn cancel(lease: &Lease, reason: Reason) -> Cancel { Cancel { lease: lease.clone(), reason } }

fn cancelled(answer: Answer) -> Option<Cancel> {
    match answer {
        Answer::Cancel(cancel) => Some(cancel),
        Answer::Work(_) | Answer::Shutdown => None,
    }
}

// --- [CASES]

#[tokio::test(start_paused = true)]
async fn ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent() -> Result<(), Failed> {
    cases::ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(&Memory).await
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::failed(Outcome::Failed)]
#[tokio::test(start_paused = true)]
async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(#[case] outcome: Outcome) -> Result<(), Failed> {
    cases::keyed_send_joins_the_work_its_key_holds_until_that_work_ends(&Memory, outcome).await
}

#[tokio::test(start_paused = true)]
async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing() -> Result<(), Failed> {
    cases::completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts() -> Result<(), Failed> {
    cases::retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges() -> Result<(), Failed> {
    cases::step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event() -> Result<(), Failed> {
    cases::wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn step_recorded_as_null_answers_null_to_its_replay() -> Result<(), Failed> { cases::step_recorded_as_null_answers_null_to_its_replay(&Memory).await }

#[tokio::test(start_paused = true)]
async fn replay_meeting_another_step_names_both_operations_by_kind_and_name() -> Result<(), Failed> {
    let (worker, queue) = Memory.opened("").await?;
    queue.send(decoded(EMPTY)?).await?;
    let first = work(&worker).await?;
    called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge","result":{}}}"#).await?;
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;
    let replay = work(&worker).await?;
    let renamed = called(&worker, &replay, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"refund"}}"#).await;
    let (charge, refund) = (Operation { kind: OperationKind::Step, name: "charge".to_owned() }, Operation { kind: OperationKind::Step, name: "refund".to_owned() });
    assert_matches!(renamed, Err(Failed::Worker(WorkerError::Diverged { id: _, recorded, met })) if (&recorded, &met) == (&charge, &refund), "a replay meeting `refund` where its run recorded `charge`");
    Ok(())
}

// --- [TIMING]

#[tokio::test(start_paused = true)]
async fn retry_waits_a_second_doubling_to_its_cap_with_no_jitter() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","retry":{"attempts":6,"cap":"2s"}"#).await?;
    queue.send(decoded(EMPTY)?).await?;
    let (thrown, stated) = (Outcome::Retry { delay: None }, Outcome::Retry { delay: PositiveDuration::new(Duration::from_secs(3)) });
    let mut reads = Vec::new();
    for outcome in [thrown, thrown, thrown, stated, thrown] {
        let held = work(&worker).await?;
        reads.push(start.elapsed());
        completed(&worker, &held, outcome).await?;
    }
    assert_eq!(reads, [0, 1, 3, 5, 8].map(Duration::from_secs), "retries after 1 s, 2 s, the cap of 2 s where doubling gives 4 s, then a stated 3 s above the cap");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn handler_is_cancelled_at_its_timeout_and_its_lease_decides_until_it_lapses_at_its_end() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"10s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    queue.send(decoded(EMPTY)?).await?;
    let (inside, lapsing) = (work(&worker).await?, work(&worker).await?);
    let (first, at) = heard(&worker, NONE, start).await?;
    let (second, _) = heard(&worker, NONE, start).await?;
    assert_eq!(
        (cancelled(first), cancelled(second), at),
        (Some(cancel(&inside.lease, Reason::Timeout)), Some(cancel(&lapsing.lease, Reason::Timeout)), Duration::from_secs(10)),
        "both handlers at 10 s"
    );
    time::sleep_until(start + Duration::from_secs(29)).await;
    completed(&worker, &inside, Outcome::Failed).await?;
    time::sleep_until(start + Duration::from_secs(30)).await;
    let late = completed(&worker, &lapsing, Outcome::Failed).await.map_err(|failure| failure.code());
    let step = called(&worker, &lapsing, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge"}}"#).await.map(drop);
    let again = work(&worker).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| envelope.lease.id).collect::<Vec<_>>();
    assert_eq!((dead, late), (vec![inside.lease.id], Err(Some(Code::Lapsed))), "a failure at 29 s decides, and one as the lease ends at 30 s is refused");
    assert_matches!(step, Err(Failed::Worker(WorkerError::Unheld { id: _, delivery: _ })), "a step on the lapsed delivery");
    assert_eq!((again.lease.id, again.lease.attempt.get()), (lapsing.lease.id, 2), "the lapsed work read again at once");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"10s","retry":{"attempts":2}"#).await?;
    let spent = queue.send(decoded(r#"{"payload":{"n":1}}"#)?).await?;
    let behind = queue.send(decoded(r#"{"payload":{"n":2},"delay":"1m"}"#)?).await?;
    for at in [0, 30] {
        let held = work(&worker).await?;
        let read_at = start.elapsed();
        let (answer, cancelled_at) = heard(&worker, NONE, start).await?;
        assert_eq!((held.lease.id.as_str(), read_at), (spent.as_str(), Duration::from_secs(at)), "setup: the read at {at} s");
        assert_eq!((cancelled(answer), cancelled_at), (Some(cancel(&held.lease, Reason::Timeout)), Duration::from_secs(at + 10)), "setup: its timeout");
    }
    let next = work(&worker).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| (envelope.lease.id, envelope.lease.attempt.get(), envelope.headers.get("dead").cloned())).collect::<Vec<_>>();
    assert_eq!((next.lease.id, start.elapsed()), (behind, Duration::from_mins(1)), "the next due work, as its delay ends");
    assert_eq!(dead, [(spent, 3, Some("attempts".to_owned()))], "dead at the read that passed its attempts");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn dead_work_stays_readable_for_its_queues_retention() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened("").await?;
    queue.send(decoded(EMPTY)?).await?;
    let held = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    time::sleep_until(start + Duration::from_millis(604_800_999)).await;
    let before = queue.dead().await?.len();
    time::sleep(Duration::from_millis(1)).await;
    assert_eq!((before, queue.dead().await?.len()), (1, 0), "a millisecond, the timer's tick, before and as seven days pass from its failure at 1 s");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn buffered_work_handed_past_its_timeout_is_cancelled_as_it_is_handed() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"2s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    queue.send(decoded(EMPTY)?).await?;
    let Answer::Work(first) = worker.poll(Poll { slots: 2 }).await? else { return Err(Failed::Setup { reason: "a poll of two slots took no work" }) };
    completed(&worker, &first, Outcome::Completed).await?;
    let handing = async {
        time::sleep_until(start + Duration::from_secs(3)).await;
        work(&worker).await
    };
    let (heard, late) = tokio::join!(heard(&worker, NONE, start), handing);
    let ((answer, at), late) = (heard?, late?);
    assert_eq!(
        (cancelled(answer), at),
        (Some(cancel(&late.lease, Reason::Timeout)), Duration::from_secs(3)),
        "work leased at 0 s with a timeout of 2 s, buffered until a poll at 3 s, beside a poll of no slot open since 0 s"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_answers_once_each_call_of_its_handlers_has_answered() -> Result<(), Failed> { cases::shutdown_answers_once_each_call_of_its_handlers_has_answered(&Memory).await }

#[tokio::test(start_paused = true)]
async fn schedule_over_a_memory_queue_enqueues_its_newest_slot_at_its_open() -> Result<(), Failed> {
    let slot = match Worker::open(decoded(r#"{"source":{"schedule":{"cron":"* * * * *","into":{"store":"memory"}}}}"#)?)? {
        Opened::Memory(worker, _queue) => decoded::<Timestamp>(work(&worker).await?.payload.get())?,
        #[cfg(feature = "postgres")]
        Opened::Postgres(_) => return Err(Failed::Setup { reason: "a memory schedule opened another store" }),
    };
    let since = Timestamp::now().duration_since(slot);
    assert_eq!((since.is_negative(), since < SignedDuration::from_mins(1)), (false, true), "the newest minute at or before now, {since:#} before it");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn work_left_unread_past_its_timeout_is_cancelled_and_handed_again_only_once_its_lease_lapses() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"2s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    let mut unread = Box::pin(worker.poll(ONE));
    assert_matches!(time::timeout(Duration::ZERO, unread.as_mut()).await, Err(Elapsed { .. }), "setup: a poll asked at 0 s");
    time::sleep_until(start + Duration::from_secs(3)).await;
    drop(unread);
    let (answer, _) = heard(&worker, ONE, start).await?;
    let again = work(&worker).await?;
    let lease = Lease { attempt: core::num::NonZero::<u32>::MIN, ..again.lease.clone() };
    assert_eq!(cancelled(answer).map(|cancel| cancel.reason), Some(Reason::Timeout), "setup: the unread work's timeout at 2 s");
    assert_eq!((again.lease.attempt.get(), start.elapsed()), (2, Duration::from_secs(30)), "work answered at 0 s and dropped unread at 3 s, read again as its lease of {lease:?} lapses");
    Ok(())
}

// --- [POLLS]

#[tokio::test(start_paused = true)]
async fn poll_with_no_free_slot_takes_no_work_and_still_hears_a_cancel() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"130s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    let running = work(&worker).await?;
    let waiting = queue.send(decoded(EMPTY)?).await?;
    let (answer, at) = heard(&worker, NONE, start).await?;
    assert_eq!((cancelled(answer), at), (Some(cancel(&running.lease, Reason::Timeout)), Duration::from_secs(130)), "a poll of no slot, {waiting} waiting");
    assert_eq!(work(&worker).await?.lease.id, waiting, "a poll of one slot, at the cancel");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn poll_dropped_before_its_answer_leases_nothing_and_one_dropped_after_hands_its_work_to_the_next_poll() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"10s""#).await?;
    let id = queue.send(decoded(EMPTY)?).await?;
    assert_matches!(time::timeout(Duration::ZERO, worker.poll(ONE)).await, Err(Elapsed { .. }), "setup: a poll dropped once it was asked");
    time::sleep(Duration::from_secs(5)).await;
    let mut unread = Box::pin(worker.poll(ONE));
    assert_matches!(time::timeout(Duration::ZERO, unread.as_mut()).await, Err(Elapsed { .. }), "setup: a poll asked at 5 s");
    time::sleep(Duration::from_secs(1)).await;
    drop(unread);
    let handed = work(&worker).await?;
    let (answer, at) = heard(&worker, NONE, start).await?;
    assert_eq!((handed.lease.id.as_str(), handed.lease.attempt.get()), (id.as_str(), 1), "the poll after one answered at 5 s and dropped unread");
    assert_eq!((cancelled(answer), at), (Some(cancel(&handed.lease, Reason::Timeout)), Duration::from_secs(15)), "10 s after the lease of the poll at 5 s");
    Ok(())
}

// --- [SHUTDOWN]

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_running_work_at_its_grace_end_releases_it_and_answers_every_later_poll_as_ended() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened("").await?;
    queue.send(decoded(EMPTY)?).await?;
    let running = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    worker.shutdown(decoded(r#"{"grace":"5s"}"#)?);
    let (answer, at) = heard(&worker, NONE, start).await?;
    let (ended, _) = heard(&worker, ONE, start).await?;
    let (later, _) = heard(&worker, ONE, start).await?;
    assert_eq!((cancelled(answer), at), (Some(cancel(&running.lease, Reason::Shutdown)), Duration::from_secs(6)), "asked at 1 s for a grace of 5 s");
    assert_matches!((ended, later), (Answer::Shutdown, Answer::Shutdown), "the poll after the cancel, and one once the task ended");
    assert_matches!(queue.send(decoded(EMPTY)?).await, Err(WorkerError::Ended { source: None }), "a send once the task ended");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn work_completed_inside_a_grace_ends_the_open_poll_at_its_completion() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened("").await?;
    queue.send(decoded(EMPTY)?).await?;
    let running = work(&worker).await?;
    worker.shutdown(decoded(r#"{"grace":"30s"}"#)?);
    let completing = async {
        time::sleep(Duration::from_secs(5)).await;
        completed(&worker, &running, Outcome::Completed).await
    };
    let (ended, done) = tokio::join!(heard(&worker, NONE, start), completing);
    done?;
    assert_matches!(ended?, (Answer::Shutdown, at) if at == Duration::from_secs(5), "the open poll, its work completed 5 s into a grace of 30 s");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_a_handler_cancelled_at_its_timeout_to_settle_inside_the_grace() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"10s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    let running = work(&worker).await?;
    let (timed, _) = heard(&worker, NONE, start).await?;
    time::sleep_until(start + Duration::from_secs(11)).await;
    worker.shutdown(decoded(r#"{"grace":"5s"}"#)?);
    let settling = async {
        time::sleep_until(start + Duration::from_secs(12)).await;
        completed(&worker, &running, Outcome::Failed).await
    };
    let (ended, settled) = tokio::join!(heard(&worker, NONE, start), settling);
    assert_eq!(cancelled(timed), Some(cancel(&running.lease, Reason::Timeout)), "setup: the handler's timeout at 10 s");
    assert_matches!((ended?, settled), ((Answer::Shutdown, at), Ok(())) if at == Duration::from_secs(12), "a shutdown asked at 11 s, its cancelled handler failing at 12 s inside the grace");
    Ok(())
}

// --- [KEYS]

#[tokio::test(start_paused = true)]
async fn key_is_the_md5_of_its_job_and_name_written_as_a_uuid() -> Result<(), Failed> {
    let (worker, _queue) = Memory.opened("").await?;
    let key = worker.call(decoded(r#"{"key":{"id":"1","name":"post"}}"#)?).await?;
    assert_matches!(key, Reply::Key(text) if text == "054f0f7a-ddbd-c885-6ad0-180970057f4e", "md5 of `1/key:post`");
    Ok(())
}

// --- [RUNTIMES]

#[test]
fn worker_opened_outside_every_runtime_runs_on_the_cores_own() -> Result<(), Failed> {
    let (worker, queue) = memory("")?;
    let awaiting = Builder::new_current_thread().build().map_err(|_unbuilt| Failed::Setup { reason: "no runtime to await on" })?;
    let (id, held) = awaiting.block_on(async { Ok::<_, Failed>((queue.send(decoded(EMPTY)?).await?, work(&worker).await?)) })?;
    assert_eq!(held.lease.id, id, "a send and a poll of a worker opened with no runtime current");
    Ok(())
}

#[test]
fn worker_whose_runtime_shut_down_answers_its_poll_with_the_end_of_its_task() -> Result<(), Failed> {
    let opened = Builder::new_current_thread().enable_all().build().map_err(|_unbuilt| Failed::Setup { reason: "no runtime to open on" })?;
    let (worker, _queue) = {
        let _entered = opened.enter();
        memory("")?
    };
    drop(opened);
    let awaiting = Builder::new_current_thread().build().map_err(|_unbuilt| Failed::Setup { reason: "no runtime to await on" })?;
    assert_matches!(awaiting.block_on(worker.poll(ONE)), Err(WorkerError::Ended { source: Some(source) }) if source.is_cancelled(), "a poll once the runtime holding its task shut down");
    Ok(())
}

#[cfg(not(feature = "postgres"))]
#[test]
fn worker_on_the_postgresql_store_is_refused_where_the_build_leaves_it_out() -> Result<(), Failed> {
    let opened = Worker::open(decoded(r#"{"source":{"queue":{"store":"postgres","url":"postgres://127.0.0.1:1/none","name":"uploads"}}}"#)?);
    assert_matches!(opened, Err(WorkerError::Unbuilt), "a build with no `postgres` feature");
    Ok(())
}
