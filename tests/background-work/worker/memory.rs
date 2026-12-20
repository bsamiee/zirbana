use core::assert_matches;
use core::cell::RefCell;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;

use jiff::Timestamp;
use rstest::rstest;
use tokio::runtime::Builder;
use tokio::sync::Notify;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_worker::error::{Operation, OperationKind, WorkerError};
use zirbana_worker::protocol::{Answer, Cancel, Lease, Outcome, Poll, PositiveDuration, Reason, Replay, Reply, Send, Stop, Waited};
use zirbana_worker::worker::{Opened, Worker};
use zirbana_worker_tests::{Failed, Memory, ONE, Opening, called, completed, decoded, memory, work};

// --- [CONSTANTS] -----------------------------------------------------------------------

const NONE: Poll = Poll { slots: 0 };

const EMPTY: &str = r#"{"payload":{}}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn heard(worker: &Worker, poll: Poll, start: Instant) -> Result<(Answer, Duration), Failed> {
    let answer = time::timeout(Duration::from_mins(3), worker.poll(poll)).await??;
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
    zirbana_worker_tests::ready_work_goes_out_in_the_order_it_grows_visible_then_in_the_order_it_was_sent(&Memory).await
}

#[rstest]
#[case::completed(Outcome::Completed)]
#[case::failed(Outcome::Failed)]
#[tokio::test(start_paused = true)]
async fn keyed_send_joins_the_work_its_key_holds_until_that_work_ends(#[case] outcome: Outcome) -> Result<(), Failed> {
    zirbana_worker_tests::keyed_send_joins_the_work_its_key_holds_until_that_work_ends(&Memory, outcome).await
}

#[tokio::test(start_paused = true)]
async fn completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing() -> Result<(), Failed> {
    zirbana_worker_tests::completion_naming_a_delivery_no_lease_holds_is_refused_and_changes_nothing(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts() -> Result<(), Failed> {
    zirbana_worker_tests::retry_reads_the_work_again_and_its_last_attempt_kills_it_with_cause_attempts(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges() -> Result<(), Failed> {
    zirbana_worker_tests::step_returns_its_first_result_to_its_replay_and_a_step_renamed_on_replay_diverges(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event() -> Result<(), Failed> {
    zirbana_worker_tests::wait_suspends_its_run_until_an_emission_of_its_name_wakes_it_with_the_event(&Memory).await
}

#[tokio::test(start_paused = true)]
async fn step_recorded_as_null_answers_null_to_its_replay() -> Result<(), Failed> { zirbana_worker_tests::step_recorded_as_null_answers_null_to_its_replay(&Memory).await }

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
    assert_matches!(
        renamed, Err(Failed::Worker(WorkerError::Diverged { id, recorded, met })) if id == first.lease.id && (&recorded, &met) == (&charge, &refund),
        "a replay meeting `refund` where its run recorded `charge`"
    );
    Ok(())
}

// --- [TIMING]

#[tokio::test(start_paused = true)]
async fn retry_waits_a_second_doubling_to_its_cap_with_no_jitter() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","retry":{"attempts":6,"cap":"2s"}"#).await?;
    queue.send(decoded(EMPTY)?).await?;
    let (thrown, stated) = (Outcome::Retry { delay: None }, Outcome::Retry { delay: PositiveDuration::new(Duration::from_secs(3)) });
    let retry = async |outcome| {
        let held = work(&worker).await?;
        let at = start.elapsed();
        completed(&worker, &held, outcome).await?;
        Ok::<_, Failed>(at)
    };
    let reads = [retry(thrown).await?, retry(thrown).await?, retry(thrown).await?, retry(stated).await?, retry(thrown).await?];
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
    let late = completed(&worker, &lapsing, Outcome::Failed).await;
    let step = called(&worker, &lapsing, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"charge"}}"#).await.map(drop);
    let again = work(&worker).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| envelope.lease.id).collect::<Vec<_>>();
    assert_eq!(dead, [inside.lease.id], "a failure at 29 s settles a cancelled handler");
    assert_matches!(late, Err(WorkerError::Unheld { id, delivery }) if id == lapsing.lease.id && delivery == lapsing.lease.delivery);
    assert_matches!(
        step,
        Err(Failed::Worker(WorkerError::Unheld { id, delivery })) if id == lapsing.lease.id && delivery == lapsing.lease.delivery
    );
    assert_eq!((&again.lease.id, again.lease.attempt.get(), start.elapsed()), (&lapsing.lease.id, 2, Duration::from_secs(30)), "lapse makes only the abandoned job visible");
    assert_ne!(again.lease.delivery, lapsing.lease.delivery, "redelivery must issue a new lease identity");
    completed(&worker, &again, Outcome::Completed).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"10s","retry":{"attempts":2}"#).await?;
    let spent = queue.send(decoded(r#"{"payload":{"n":1}}"#)?).await?;
    let behind = queue.send(decoded(r#"{"payload":{"n":2},"delay":"1m"}"#)?).await?;
    let lapse = async |at| {
        let held = work(&worker).await?;
        let read_at = start.elapsed();
        let (answer, cancelled_at) = heard(&worker, NONE, start).await?;
        assert_eq!((held.lease.id.as_str(), read_at), (spent.as_str(), Duration::from_secs(at)), "setup: the read at {at} s");
        assert_eq!((cancelled(answer), cancelled_at), (Some(cancel(&held.lease, Reason::Timeout)), Duration::from_secs(at + 10)), "setup: its timeout");
        Ok::<_, Failed>(())
    };
    lapse(0).await?;
    lapse(30).await?;
    let next = work(&worker).await?;
    let dead = queue.dead().await?.into_iter().map(|envelope| (envelope.lease.id, envelope.lease.attempt.get(), envelope.headers.get("dead").cloned())).collect::<Vec<_>>();
    assert_eq!((next.lease.id, start.elapsed()), (behind, Duration::from_mins(1)), "the next due work, as its delay ends");
    assert_eq!(dead, [(spent, 3, Some("attempts".to_owned()))], "dead at the read that passed its attempts");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn dead_work_stays_readable_for_its_queues_retention() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = memory("")?;
    let id = queue.send(decoded(r#"{"payload":73,"headers":{"tenant":"media"}}"#)?).await?;
    let held = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    time::sleep_until(start + Duration::from_millis(604_800_999)).await;
    let before = queue.dead().await?;
    assert_matches!(&before[..], [job] if job.lease.id == id && job.lease.attempt.get() == 1);
    let found = before.iter().map(|job| (job.payload.get(), job.headers.get("dead").map(String::as_str), job.headers.get("tenant").map(String::as_str))).collect::<Vec<_>>();
    assert_eq!(found, [("73", Some("failed"), Some("media"))], "retention starts at failure and preserves the failed work");
    time::sleep(Duration::from_millis(1)).await;
    assert_eq!((queue.dead().await?.len(), queue.replay(id).await?), (0, Replay::Unavailable), "the retention boundary ends both inspection and replay");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn buffered_work_handed_past_its_timeout_is_cancelled_as_it_is_handed() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = Memory.opened(r#","timeout":"2s""#).await?;
    queue.send(decoded(EMPTY)?).await?;
    queue.send(decoded(EMPTY)?).await?;
    let first = match worker.poll(Poll { slots: 2 }).await? {
        Answer::Work(first) => Ok(first),
        answer @ (Answer::Cancel(_) | Answer::Shutdown) => Err(Failed::Unworked { answer }),
    }?;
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
async fn shutdown_answers_once_each_call_of_its_handlers_has_answered() -> Result<(), Failed> { zirbana_worker_tests::shutdown_answers_once_each_call_of_its_handlers_has_answered(&Memory).await }

#[tokio::test(start_paused = true)]
async fn schedule_over_a_memory_queue_enqueues_its_newest_slot_at_its_open() -> Result<(), Failed> {
    let before = Timestamp::now();
    let (worker, queue) = match Worker::open(decoded(r#"{"source":{"schedule":{"cron":"* * * * *","into":{"store":"memory"}}}}"#)?)? {
        Opened::Memory(worker, queue) => Ok((worker, queue)),
        Opened::Postgres(_) => Err(Failed::WrongStore),
    }?;
    let job = work(&worker).await?;
    let after = Timestamp::now();
    let minute = |at: Timestamp| Timestamp::constant(at.as_second().div_euclid(60) * 60, 0);
    let slot = job.decode::<Timestamp>()?;
    assert_eq!(slot, minute(slot), "a cron occurrence belongs to a whole UTC minute");
    assert!((minute(before)..=minute(after)).contains(&slot), "occurrence {slot} is outside the opening's wall-clock interval {before} to {after}");
    completed(&worker, &job, Outcome::Completed).await?;

    let sent = queue.send(Send::new(&73)?).await?;
    let next = work(&worker).await?;
    let next_wall = Timestamp::now();
    let scheduled = next.decode::<Timestamp>().ok();
    assert_matches!((next.lease.id == sent, scheduled), (true, None) | (false, Some(_)), "contacts the queue after the occurrence has settled",);
    scheduled.into_iter().for_each(|scheduled| assert!((slot < scheduled) && (scheduled <= minute(next_wall)), "a later poll may observe a new calendar minute, never a duplicate of {slot}",));
    completed(&worker, &next, Outcome::Completed).await?;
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
    assert_matches!(
        answer,
        Answer::Cancel(Cancel { lease, reason: Reason::Timeout }) if lease.id == again.lease.id && lease.attempt.get() == 1 && lease.delivery != again.lease.delivery
    );
    assert_eq!((again.lease.attempt.get(), start.elapsed()), (2, Duration::from_secs(30)), "dropping the unread answer preserves the original lease deadline");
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
    worker.shutdown(decoded(r#"{"grace":"1s"}"#)?);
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
    let awaiting = Builder::new_current_thread().enable_time().build()?;
    let (id, held) = awaiting.block_on(async { Ok::<_, Failed>((queue.send(decoded(EMPTY)?).await?, work(&worker).await?)) })?;
    assert_eq!(held.lease.id, id, "a send and a poll of a worker opened with no runtime current");
    Ok(())
}

#[test]
fn worker_whose_runtime_shut_down_answers_its_poll_with_the_end_of_its_task() -> Result<(), Failed> {
    let opened = Builder::new_current_thread().enable_all().build()?;
    let (worker, _queue) = {
        let _entered = opened.enter();
        memory("")?
    };
    drop(opened);
    let awaiting = Builder::new_current_thread().enable_time().build()?;
    assert_matches!(awaiting.block_on(worker.poll(ONE)), Err(WorkerError::Ended { source: Some(source) }) if source.is_cancelled(), "a poll once the runtime holding its task shut down");
    Ok(())
}

// --- [REPLAY] --------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn dead_letter_replay_waits_for_its_key_then_restores_the_journal_and_attempt_budget() -> Result<(), Failed> {
    let (worker, queue) = memory(r#","retry":{"attempts":1}"#)?;
    let id = queue.send(decoded(r#"{"payload":"invoice 73","key":"invoice:73","headers":{"tenant":"media"}}"#)?).await?;
    let first = work(&worker).await?;
    let original = called(&worker, &first, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"reserve","result":"R3"}}"#).await?;
    assert_matches!(original, Reply::Step { result: Some(result) } if result.get() == r#""R3""#);
    completed(&worker, &first, Outcome::Retry { delay: None }).await?;

    let successor = queue.send(decoded(r#"{"payload":"invoice 73 revised","key":"invoice:73"}"#)?).await?;
    assert_eq!(queue.replay(id.clone()).await?, Replay::KeyInUse, "an active replacement owns the invoice key");
    assert_matches!(queue.dead().await?.as_slice(), [failed] if failed.lease.id == id && failed.headers.get("dead").map(String::as_str) == Some("attempts"));
    let current = work(&worker).await?;
    assert_eq!(current.lease.id, successor, "refused replay leaves the replacement available");
    completed(&worker, &current, Outcome::Completed).await?;

    assert_eq!(queue.replay(id.clone()).await?, Replay::Queued, "the key becomes available after the replacement leaves");
    assert_eq!(queue.replay(id.clone()).await?, Replay::Unavailable, "an already queued job cannot be replayed again");
    let restored = work(&worker).await?;
    assert_eq!((&restored.lease.id, restored.lease.attempt.get(), restored.decode::<&str>()?), (&id, 1, "invoice 73"), "the replay preserves the job and starts a fresh attempt budget");
    assert_ne!(restored.lease.delivery, first.lease.delivery, "the failed attempt's delivery cannot be reused");
    assert_eq!(restored.headers.get("tenant").map(String::as_str), Some("media"), "the original tenant reaches the restored handler");
    assert_matches!(
        called(&worker, &restored, r#"{"step":{"id":"<id>","delivery":"<delivery>","name":"reserve"}}"#).await?,
        Reply::Step { result: Some(result) } if result.get() == r#""R3""#
    );
    completed(&worker, &restored, Outcome::Completed).await?;
    assert_eq!(queue.dead().await?.len(), 0, "the restored job can complete without another dead letter");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn replayed_wait_uses_its_original_deadline_and_excludes_a_late_emission() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = memory("")?;
    let id = queue.send(Send::new(&73)?).await?;
    let first = work(&worker).await?;
    let wait = r#"{"wait":{"id":"<id>","delivery":"<delivery>","name":"invoice:73","timeout":"2s"}}"#;
    assert_matches!(called(&worker, &first, wait).await?, Reply::Wait(None));

    let replay = work(&worker).await?;
    assert_eq!((&replay.lease.id, replay.lease.attempt.get(), start.elapsed()), (&id, 1, Duration::from_secs(2)), "the original deadline resumes the same attempt");
    time::sleep(Duration::from_millis(1)).await;
    assert_matches!(worker.call(decoded(r#"{"emit":{"queue":"memory","name":"invoice:73","payload":"too late"}}"#)?).await?, Reply::Emit(0));
    assert_matches!(called(&worker, &replay, &wait.replace("2s", "1h")).await?, Reply::Wait(Some(Waited::Timeout)));
    completed(&worker, &replay, Outcome::Completed).await?;
    assert_eq!(queue.dead().await?.len(), 0, "a decided timeout belongs to the replayed journal");
    Ok(())
}

// --- [RUNNER] --------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn runner_waits_for_a_free_slot_recovers_from_handler_timeout_and_delivers_payload_errors() -> Result<(), Failed> {
    let start = Instant::now();
    let (worker, queue) = memory(r#","timeout":"2s""#)?;
    let slow = queue.send(Send::new(&73_u32)?).await?;
    let malformed = queue.send(Send::new(&"not a number")?).await?;
    let stop = Notify::new();
    let seen = RefCell::new(Vec::new());
    let run = worker.run::<u32>(NonZero::<u16>::MIN, Stop::default(), stop.notified(), async |delivery| {
        let envelope = delivery.envelope();
        let payload = envelope.payload.as_ref().copied().map_err(serde_json::Error::classify);
        let attempt = envelope.lease.attempt.get();
        seen.borrow_mut().push((envelope.lease.clone(), payload, start.elapsed()));
        match (payload, attempt) {
            (Ok(73), 1) => pending::<Outcome>().await,
            (Err(serde_json::error::Category::Data), _) => Outcome::Failed,
            _ => {
                stop.notify_one();
                Outcome::Completed
            }
        }
    });
    time::timeout(Duration::from_secs(10), run).await??;

    let seen = seen.into_inner();
    let deliveries = seen.iter().map(|(lease, payload, at)| (lease.id.as_str(), lease.attempt.get(), *payload, *at)).collect::<Vec<_>>();
    assert_eq!(
        deliveries,
        [(slow.as_str(), 1, Ok(73), Duration::ZERO), (malformed.as_str(), 1, Err(serde_json::error::Category::Data), Duration::from_secs(2)), (slow.as_str(), 2, Ok(73), Duration::from_secs(3)),],
        "the only slot stays with the timed-out handler, then retries after its declared backoff",
    );
    assert_matches!(&seen[..], [(first, _, _), (_, _, _), (retry, _, _)] if first.delivery != retry.delivery);
    assert_matches!(queue.dead().await, Err(WorkerError::Ended { source: None }));
    Ok(())
}
