use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;

use jiff::Timestamp;
use jiff::tz::Offset;
use rstest::rstest;
use tokio::runtime::Builder;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use zirbana_jobs::{
    DeadLetterCause, HandlerRequest, HandlerResponse, InitialPosition, JobsError, MemoryQueue, MemoryStream, NewJob, Outcome, PositiveDuration, Replay, Shutdown, SignalResult, WorkerConfig,
};
use zirbana_jobs_tests::{Case, Failed, ONE, completed, work};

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

// --- [STREAMS]

#[tokio::test(start_paused = true)]
async fn a_retained_stream_lease_keeps_its_failure_payload_after_the_record_ages_out() -> Result<(), Failed> {
    let lifetime = Duration::from_secs(1);
    let stream = MemoryStream::new("changes", const { PositiveDuration::new(Duration::from_secs(1)).unwrap() });
    let _record = stream.append(NewJob::new(&73_u32)?);
    let indexed = stream.worker("index".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let delivered = work(&indexed).await?;
    assert_eq!((delivered.position, delivered.decode::<u32>()?), (Some(0), 73));
    time::advance(lifetime).await;
    let _next_record = stream.append(NewJob::new(&74_u32)?);
    let exported = stream.worker("export".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let next = work(&exported).await?;
    assert_eq!((next.position, next.decode::<u32>()?), (Some(1), 74));

    completed(&indexed, &delivered, Outcome::Failed).await?;
    let letters = stream.dead_letters(NonZero::<u16>::MIN);
    assert_matches!(letters.as_slice(), [letter] if letter.id == delivered.lease.id && letter.cause == DeadLetterCause::Failed
        && letter.stream.as_ref().is_some_and(|origin| origin.group == "index" && origin.position == 0));
    assert_eq!(letters.first().map(zirbana_jobs::DeadLetter::decode::<u32>).transpose()?, Some(73));
    completed(&exported, &next, Outcome::Completed).await?;
    indexed.close(Shutdown::default()).await?;
    exported.close(Shutdown::default()).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn replicas_of_a_group_share_a_stream_and_records_of_one_key_stay_in_order() -> Result<(), Failed> {
    let stream = MemoryStream::new("changes", PositiveDuration::week());
    let append = |key: Option<&str>, number: u32| Ok::<_, Failed>(stream.append(NewJob { key: key.map(str::to_owned), ..NewJob::new(&number)? }));
    for (key, number) in [(Some("cart"), 1), (Some("cart"), 2), (None, 3)] {
        append(key, number)?;
    }
    let replica = || stream.worker("index".to_owned(), InitialPosition::Start, WorkerConfig::default());
    let (one, two) = (replica(), replica());
    let first = work(&one).await?;
    let unkeyed = work(&two).await?;
    assert_eq!((first.decode::<u32>()?, unkeyed.decode::<u32>()?), (1, 3), "the second replica passes the record held back by its key");
    append(Some("order"), 4)?;
    completed(&two, &unkeyed, Outcome::Completed).await?;
    let other = work(&two).await?;
    assert_eq!(other.decode::<u32>()?, 4, "another key continues");
    completed(&one, &first, Outcome::Failed).await?;
    let next = work(&one).await?;
    assert_eq!((next.decode::<u32>()?, next.position), (2, Some(1)), "a dead letter lets its key continue");
    completed(&one, &next, Outcome::Completed).await?;
    completed(&two, &other, Outcome::Completed).await?;
    let groups = stream.statistics().consumer_groups;
    assert_matches!(groups.as_slice(), [group] if (group.position, group.lag, group.leased) == (4, 0, 0));
    assert!(stream.seek("index", InitialPosition::At(3)), "an idle group moves with its workers running");
    assert_eq!(work(&one).await?.decode::<u32>()?, 4);
    assert!(!stream.seek("index", InitialPosition::Start), "a group with a record in hand stays");
    Ok(())
}

// --- [WORKFLOWS]

#[tokio::test(start_paused = true)]
async fn a_wait_reuses_its_deadline_and_excludes_a_late_emission() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let start = Instant::now();
    let id = queue.send(NewJob::new(&73)?);
    let first = work(&worker).await?;
    let wait = |delivery, timeout| HandlerRequest::Wait { id: id.clone(), delivery, name: "approved:73".to_owned(), timeout };
    let timeout = const { PositiveDuration::new(Duration::from_secs(2)).unwrap() };
    assert_matches!(worker.handle(wait(first.lease.delivery, timeout)).await?, HandlerResponse::Wait(None), "a missing event suspends the original delivery");
    let replay = work(&worker).await?;
    assert_eq!((&replay.lease.id, replay.lease.attempt.get(), start.elapsed()), (&id, 1, timeout.get()), "the original deadline resumes the same attempt");
    time::sleep_until(start + timeout.get() + Duration::from_millis(1)).await;
    assert_eq!(queue.signal("approved:73".to_owned(), &"too late")?, 0, "an event after the deadline wakes no delivery");
    let later = const { PositiveDuration::new(Duration::from_hours(1)).unwrap() };
    assert_matches!(
        worker.handle(wait(replay.lease.delivery.clone(), later)).await?,
        HandlerResponse::Wait(Some(SignalResult::Timeout)),
        "a replay changing the declaration keeps the original timeout",
    );
    completed(&worker, &replay, Outcome::Completed).await?;
    assert_matches!(queue.dead_letters(NonZero::<u16>::MIN).as_slice(), [], "the recorded timeout completes the journal");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_new_code_version_resumes_a_journal_and_retires_the_old_version_for_that_job() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let version = |revision: &str| WorkerConfig { version: Some(revision.to_owned()), ..WorkerConfig::default() };
    let original = queue.worker(version("before"));
    let replacement = queue.worker(version("after"));
    let id = queue.send(NewJob::new(&73)?);
    let first = work(&original).await?;
    let step = |delivery, result| HandlerRequest::Step { id: id.clone(), delivery, name: "charge".to_owned(), result };
    let receipt = "R3";
    assert_matches!(
        original.handle(step(first.lease.delivery.clone(), Some(serde_json::value::to_raw_value(&receipt)?))).await?,
        HandlerResponse::Step { result: Some(result) } if result.get() == r#""R3""#,
        "the original version commits a charge before handing off",
    );
    completed(&original, &first, Outcome::Retry { delay: None }).await?;
    let adopted = work(&replacement).await?;
    assert_eq!((&adopted.lease.id, adopted.lease.attempt.get()), (&id, 2), "the new worker leases the original job");
    assert_matches!(
        replacement.handle(step(adopted.lease.delivery.clone(), None)).await?,
        HandlerResponse::Step { result: Some(result) } if result.get() == r#""R3""#,
        "the new version reads the existing journal",
    );
    completed(&replacement, &adopted, Outcome::Retry { delay: None }).await?;
    let pending = queue.send(NewJob::new(&74)?.with_delay(const { PositiveDuration::new(Duration::from_secs(3)).unwrap() }));
    let eligible = work(&original).await?;
    assert_eq!((&eligible.lease.id, eligible.decode::<u32>()?), (&pending, 74), "the old worker passes the due versioned job and can still lease unrelated work");
    completed(&original, &eligible, Outcome::Completed).await?;
    let resumed = work(&replacement).await?;
    assert_eq!((&resumed.lease.id, resumed.lease.attempt.get()), (&id, 3), "the new worker still owns the journal's next attempt");
    replacement.handle(step(resumed.lease.delivery.clone(), None)).await?;
    completed(&replacement, &resumed, Outcome::Completed).await?;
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
    let letters = queue.dead_letters(NonZero::<u16>::MIN);
    assert_matches!(
        letters.as_slice(),
        [letter] if letter.id == id && letter.attempt.get() == 1 && letter.cause == DeadLetterCause::Failed
            && letter.enqueued == held.enqueued && letter.finished >= letter.enqueued
            && letter.payload.get() == "73" && letter.headers.get("tenant").map(String::as_str) == Some("media"),
        "retention runs from failure and preserves the event evidence",
    );
    time::sleep_until(expires).await;
    assert_matches!(queue.dead_letters(NonZero::<u16>::MIN).as_slice(), [], "the letter becomes invisible at its retention boundary");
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
    let cron = format!("0 {} * * {}", slot.hour(), slot.weekday().to_sunday_zero_offset()).parse()?;
    let config = WorkerConfig { schedule: Some(cron), ..WorkerConfig::default() };
    let worker = queue.worker(config.clone());
    let job = work(&worker).await?;
    assert_eq!(job.decode::<Timestamp>()?, occurrence, "opening publishes the latest due slot");
    completed(&worker, &job, Outcome::Completed).await?;

    let replacement = queue.worker(config);
    let sent = queue.send(NewJob::new(&73)?);
    let marker = work(&replacement).await?;
    assert_eq!((&marker.lease.id, marker.decode::<u32>()?), (&sent, 73), "another worker shares the same queue");
    completed(&replacement, &marker, Outcome::Completed).await?;
    assert_matches!(time::timeout(Duration::from_secs(1), replacement.poll(ONE)).await, Err(Elapsed { .. }), "two schedulers cannot enqueue the same occurrence again",);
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
            worker.poll(ONE).await,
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
