use core::{assert_matches, cell::Cell, num::NonZero};

use proptest::{prelude::ProptestConfig, property_test};
use rstest::rstest;
use tokio::{sync::Notify, time::advance};
use zirbana_faults::paused;
use zirbana_jobs::{
    DeadLetterCause, DeadLetterFilter, EffectOutcome, JobStatus, JobsError, MemoryQueue, MissedTimes, NewJob, Outcome, PendingEffect, PositiveDuration, Replay, SignalResult, StepError,
};
use zirbana_jobs_tests::{Command, Failed, commands, follows, schedules::replicas_send_missed_times_once, versions::an_older_version_finishes_its_runs_and_takes_no_new_job, work};

use crate::{ONE_SLOT, decode, seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn memory_queue_follows_the_delivery_model(#[strategy = commands()] commands: Vec<Command>) { paused(follows(&MemoryQueue::new(PositiveDuration::MAX), &commands))??; }

#[tokio::test(start_paused = true)]
async fn cancellation_keeps_the_charge_receipt_without_pinning_an_expired_signal() -> Result<(), Failed> {
    let queue = MemoryQueue::new(seconds(1));
    let cancelled = queue.send(NewJob::new(&7)?);
    queue.signal("approval".to_owned(), &false)?;
    let (stop, charge) = (Notify::new(), Cell::new(None));
    queue
        .worker(worker_config())
        .run(ONE_SLOT, stop.notified(), async |delivery| {
            let lookup = async |_, _: Option<&str>| Ok::<_, JobsError>(EffectOutcome::<()>::Absent);
            let dispatch = async |_| Ok(EffectOutcome::Unknown { receipt: Some(cancelled.to_string()) });
            charge.set(Some(delivery.step_external("charge", lookup, dispatch).await));
            stop.notify_one();
            Outcome::Retry { delay: Some(seconds(30).get()), reason: None }
        })
        .await?;
    let (key, receipt) = match charge.into_inner() {
        Some(Err(StepError::Worker(JobsError::ExternalUnknown { key, receipt: Some(receipt), .. }))) => (key, receipt),
        other => return Err(Failed::Unlike(format!("expected a pending charge, got {other:?}"))),
    };
    assert!(queue.cancel(cancelled));
    let finished = match queue.status(cancelled) {
        Some(JobStatus::Cancelled { at }) => at,
        other => return Err(Failed::Unlike(format!("expected cancellation, got {other:?}"))),
    };
    assert!(queue.release_dead(cancelled, finished));
    advance(seconds(2).get()).await;
    let letters = queue.dead_letters(DeadLetterFilter { limit: NonZero::<u16>::MIN, cause: Some(DeadLetterCause::Cancelled), .. });
    let [letter] = letters.as_array().ok_or_else(|| Failed::Unlike(format!("expected a cancelled charge, got {letters:?}")))?;
    assert_eq!(letter.pending_effects, [PendingEffect { key, name: "charge".to_owned(), parent: None, receipt: Some(receipt) }]);
    assert_eq!(queue.replay(cancelled, finished), Replay::Unavailable);
    let next = queue.send(NewJob::new(&8)?);
    let worker = queue.worker(worker_config());
    let job = work(&worker).await?;
    assert_matches!(worker.wait(&job.lease, "approval", seconds(30)).await?, None);
    assert_eq!(queue.signal("approval".to_owned(), &true)?, 1);
    let resumed = work(&worker).await?;
    assert_eq!(resumed.lease.id, next);
    assert_matches!(worker.complete(job.lease.completion(Outcome::Completed)).await, Err(JobsError::LeaseLost { id, delivery }) if id == next && delivery == job.lease.delivery);
    assert_matches!(worker.wait(&resumed.lease, "approval", seconds(30)).await?, Some(SignalResult::Signal(payload)) if decode::<bool>(payload.get())?);
    worker.complete(resumed.lease.completion(Outcome::Completed)).await?;
    worker.close().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn replay_starts_a_fresh_key_window_when_the_job_ends_again() -> Result<(), Failed> {
    let (queue, window) = (MemoryQueue::new(seconds(4)), seconds(10));
    let order = NewJob::new(&7)?.with_key("order-7".to_owned()).with_key_retention(window);
    let id = queue.send(order.clone());
    let worker = queue.worker(worker_config());
    let finish = async |outcome| {
        let job = work(&worker).await?;
        assert_eq!(job.lease.id, id);
        Ok::<_, Failed>(worker.complete(job.lease.completion(outcome)).await?)
    };
    finish(Outcome::Failed { reason: None }).await?;
    advance(window.get() / 2).await;
    let letters = queue.dead_letters(DeadLetterFilter { limit: NonZero::<u16>::MIN, key: order.key.clone(), .. });
    let [letter] = letters.as_array().ok_or_else(|| Failed::Unlike(format!("expected a failed order, got {letters:?}")))?;
    assert_eq!(queue.replay(id, letter.finished), Replay::Queued);
    finish(Outcome::Completed).await?;
    worker.close().await?;
    advance(window.get() / 2).await;
    assert_eq!(queue.send(order.clone()), id, "the original expiry cannot remove the renewed claim");
    advance(window.get() / 2).await;
    assert_ne!(queue.send(order), id, "sending a duplicate did not extend the window");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn replicas_send_each_missed_time_once(#[values(MissedTimes::All, MissedTimes::Newest, MissedTimes::Skip)] missed: MissedTimes) -> Result<(), Failed> {
    replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week()), missed).await
}

#[tokio::test(start_paused = true)]
async fn older_workers_finish_started_jobs_and_leave_new_jobs_to_newer_workers() -> Result<(), Failed> {
    an_older_version_finishes_its_runs_and_takes_no_new_job(&MemoryQueue::new(PositiveDuration::week())).await
}
