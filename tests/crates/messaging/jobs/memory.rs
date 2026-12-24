use core::assert_matches;
use core::time::Duration;

use jiff::Timestamp;
use jiff::tz::Offset;
use rstest::rstest;
use tokio::runtime::Builder;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_jobs::{Cron, DeadLetterCause, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Replay, SignalResult, WorkerConfig};
use zirbana_jobs_tests::{Case, Failed, completed, work};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTRACT]

#[rstest]
#[case::visibility(Case::Visibility)]
#[case::completed_key(Case::CompletedKey)]
#[case::failed_key(Case::FailedKey)]
#[case::completion_fence(Case::CompletionFence)]
#[case::retry_budget(Case::RetryBudget)]
#[case::journal_divergence(Case::JournalDivergence)]
#[case::null_journal(Case::NullJournal)]
#[case::wait_event(Case::WaitEvent)]
#[case::graceful_shutdown(Case::GracefulShutdown)]
#[case::dead_letter_replay(Case::DeadLetterReplay)]
#[case::missed_all(Case::MissedAll)]
#[case::missed_newest(Case::MissedNewest)]
#[case::missed_skip(Case::MissedSkip)]
#[tokio::test(start_paused = true)]
async fn queue_contract(#[case] case: Case) -> Result<(), Failed> { case.run(&MemoryQueue::new(PositiveDuration::week())).await }

// --- [WORKFLOWS]

#[tokio::test(start_paused = true)]
async fn a_wait_reuses_its_deadline_and_excludes_a_late_emission() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let start = Instant::now();
    let id = queue.send(NewJob::new(&73)?);
    let first = work(&worker).await?;
    let timeout = const { PositiveDuration::new(Duration::from_secs(2)).unwrap() };
    assert_matches!(worker.wait(&first.lease, "approved:73", timeout).await?, None, "a missing event suspends the original delivery");
    let replay = work(&worker).await?;
    assert_eq!((&replay.lease.id, replay.lease.attempt.get(), start.elapsed()), (&id, 1, timeout.get()), "the original deadline resumes the same attempt");
    time::sleep_until(start + timeout.get() + Duration::from_millis(1)).await;
    assert_eq!(queue.signal("approved:73".to_owned(), &"too late")?, 0, "an event after the deadline wakes no delivery");
    let later = const { PositiveDuration::new(Duration::from_hours(1)).unwrap() };
    assert_matches!(worker.wait(&replay.lease, "approved:73", later).await?, Some(SignalResult::Timeout), "a replay changing the declaration keeps the original timeout",);
    completed(&worker, &replay, Outcome::Completed).await?;
    assert_matches!(queue.dead_letters().as_slice(), [], "the recorded timeout completes the journal");
    Ok(())
}

// --- [RETENTION]

#[tokio::test(start_paused = true)]
async fn retention_expires_a_dead_letter_by_its_failure_time() -> Result<(), Failed> {
    let retention = const { PositiveDuration::new(Duration::from_secs(3)).unwrap() };
    let queue = MemoryQueue::new(retention);
    let id = queue.send(NewJob::new(&73)?.with_header("tenant".to_owned(), "media".to_owned()));
    let worker = queue.worker(WorkerConfig::default());
    let held = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    completed(&worker, &held, Outcome::Failed).await?;
    let expires = Instant::now() + retention.get();
    time::sleep_until(expires - Duration::from_millis(1)).await;
    let letters = queue.dead_letters();
    assert_matches!(
        letters.as_slice(),
        [letter] if letter.id == id && letter.attempt.get() == 1 && letter.cause == DeadLetterCause::Failed
            && letter.enqueued == held.enqueued && letter.finished >= letter.enqueued
            && letter.payload.get() == "73" && letter.headers.get("tenant").map(String::as_str) == Some("media"),
        "retention runs from failure and preserves the event evidence",
    );
    time::sleep_until(expires).await;
    assert_matches!(queue.dead_letters().as_slice(), [], "the letter becomes invisible at its retention boundary");
    assert_eq!(queue.replay(&id), Replay::Unavailable, "an expired job cannot be replayed");
    Ok(())
}

// --- [SCHEDULING]

#[tokio::test(start_paused = true)]
async fn workers_share_the_latest_scheduled_occurrence() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let hour = 60 * 60;
    let seconds = Timestamp::now().as_second();
    let occurrence = Timestamp::constant((seconds.div_euclid(hour) - 1) * hour, 0);
    let slot = Offset::UTC.to_datetime(occurrence);
    let cron = format!("0 {} * * {}", slot.hour(), slot.weekday().to_sunday_zero_offset()).parse::<Cron>()?;
    let config = WorkerConfig { schedule: Some(cron.into()), ..WorkerConfig::default() };
    let worker = queue.worker(config.clone());
    let job = work(&worker).await?;
    assert_eq!(job.decode::<Timestamp>()?, occurrence, "opening publishes the latest due slot");
    completed(&worker, &job, Outcome::Completed).await?;

    let replacement = queue.worker(config);
    let sent = queue.send(NewJob::new(&73)?);
    let marker = work(&replacement).await?;
    assert_eq!((&marker.lease.id, marker.decode::<u32>()?), (&sent, 73), "another worker shares the same queue");
    completed(&replacement, &marker, Outcome::Completed).await?;
    assert_matches!(time::timeout(Duration::from_secs(1), replacement.poll(1)).await, Err(Elapsed { .. }), "two schedulers cannot enqueue the same occurrence again",);
    Ok(())
}

// --- [RUNTIME]

#[test]
fn a_queue_holds_work_across_worker_runtime_exit() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let opened = Builder::new_current_thread().enable_time().build()?;
    let worker = opened.block_on(async { queue.worker(WorkerConfig::default()) });
    drop(opened);

    let awaiting = Builder::new_current_thread().enable_time().build()?;
    awaiting.block_on(async {
        assert_matches!(
            worker.poll(1).await,
            Err(JobsError::WorkerStopped { source: Some(source) }) if source.is_cancelled(),
            "polling the ended worker reports its cancelled task",
        );
        let id = queue.send(NewJob::new(&73)?);
        let replacement = queue.worker(WorkerConfig::default());
        let held = work(&replacement).await?;
        assert_eq!((held.lease.id.as_str(), held.decode::<u32>()?), (id.as_str(), 73), "the independent queue can still supply a later worker");
        completed(&replacement, &held, Outcome::Completed).await?;
        Ok(())
    })
}
