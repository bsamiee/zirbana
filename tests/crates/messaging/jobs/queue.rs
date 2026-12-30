use core::{assert_matches, cell::Cell, num::NonZero, time::Duration};

use proptest::{prelude::ProptestConfig, property_test};
use rstest::rstest;
use tokio::{
    sync::Notify,
    time::{advance, sleep, timeout},
};
use zirbana_faults::{block_on_paused, cancel_after};
use zirbana_jobs::{
    DeadLetter, DeadLetterCause, DeadLetterFilter, EffectOutcome, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, Pause, PendingEffect, PositiveDuration, Replay, SignalResult, StepError,
    WorkerConfig,
};
use zirbana_jobs_tests::{Command, Failed, commands, follows, schedules::replicas_send_missed_times_once, versions::runs_stay_with_their_version_while_one_of_its_workers_lives, work};

use crate::{LEASE, ONE_SLOT, decode, seconds, worker_config};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELIVERY]

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn memory_queue_follows_the_delivery_model(#[strategy = commands()] commands: Vec<Command>) { block_on_paused(follows(&MemoryQueue::new(PositiveDuration::MAX), &commands))??; }

// --- [RETENTION]

#[tokio::test(start_paused = true)]
async fn cancellation_keeps_the_charge_receipt_without_pinning_an_expired_signal() -> Result<(), Failed> {
    let queue = MemoryQueue::new(seconds(1));
    let cancelled = queue.send(NewJob::new(&7)?);
    queue.signal("approval".to_owned(), &false)?;
    let (stop, charge) = (Notify::new(), Cell::new(None));
    queue
        .worker(worker_config())
        .run(ONE_SLOT, stop.notified(), async |mut delivery| {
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
    let unfinished = || queue.dead_letters(DeadLetterFilter { limit: NonZero::<u16>::MIN, cause: Some(DeadLetterCause::Cancelled), .. });
    let occurrence = unfinished().first().map(DeadLetter::occurrence).ok_or(Failed::Stopped)?;
    assert!(queue.release_dead(occurrence));
    advance(seconds(2).get()).await;
    let letters = unfinished();
    let [letter] = letters.as_array().ok_or_else(|| Failed::Unlike(format!("expected a cancelled charge, got {letters:?}")))?;
    assert_eq!(letter.pending_effects, [PendingEffect { key, name: "charge".to_owned(), parent: None, receipt: Some(receipt) }]);
    assert_eq!(queue.replay(occurrence), Replay::Unavailable);
    let next = queue.send(NewJob::new(&8)?);
    let worker = queue.worker(worker_config());
    let job = work(&worker).await?;
    assert_matches!(job.wait("approval", seconds(30)).await, Err(Pause::Suspended));
    assert_eq!(queue.signal("approval".to_owned(), &true)?, 1);
    let (resumed, approval) = work(&worker).await?.wait("approval", seconds(30)).await?;
    assert_eq!(resumed.envelope().lease.id, next);
    assert_matches!(approval, SignalResult::Signal(payload) if decode::<bool>(payload.get())?);
    resumed.complete(Outcome::Completed).await?;
    worker.close().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn replay_starts_a_fresh_key_window_when_the_job_ends_again() -> Result<(), Failed> {
    let (queue, window) = (MemoryQueue::new(seconds(4)), seconds(10));
    let key = "order-7".to_owned();
    let order = NewJob::new(&7)?.with_retained_key(key.clone(), window);
    let id = queue.send(order.clone());
    let worker = queue.worker(worker_config());
    let finish = async |outcome| {
        let job = work(&worker).await?;
        assert_eq!(job.envelope().lease.id, id);
        Ok::<_, Failed>(job.complete(outcome).await?)
    };
    finish(Outcome::Failed { reason: None }).await?;
    advance(window.get() / 2).await;
    let letters = queue.dead_letters(DeadLetterFilter { limit: NonZero::<u16>::MIN, key: Some(key), .. });
    let [letter] = letters.as_array().ok_or_else(|| Failed::Unlike(format!("expected a failed order, got {letters:?}")))?;
    assert_eq!(queue.replay(letter.occurrence()), Replay::Queued);
    finish(Outcome::Completed).await?;
    worker.close().await?;
    advance(window.get() / 2).await;
    assert_eq!(queue.send(order.clone()), id, "the original expiry cannot remove the renewed claim");
    advance(window.get() / 2).await;
    assert_ne!(queue.send(order), id, "sending a duplicate did not extend the window");
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::while_its_queue_is_paused(true, None)]
#[case::while_its_version_is_absent(false, Some("v2"))]
#[tokio::test(start_paused = true)]
async fn a_job_nobody_may_take_ends_at_its_deadline_and_frees_its_key(#[case] pauses: bool, #[case] routed: Option<&str>) -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let order = NewJob::new(&7)?.with_key("order-7".to_owned()).with_deadline(seconds(10));
    let id = queue.send(order.clone());
    let worker = queue.worker(worker_config());
    let reason = Some("card declined".to_owned());
    work(&worker).await?.complete(Outcome::Retry { delay: Some(seconds(1).get()), reason: reason.clone() }).await?;
    assert_eq!(queue.pause(pauses), pauses);
    routed.into_iter().for_each(|version| assert_eq!(queue.route_to_version(version), 1, "runs routed to {version}"));
    advance(seconds(10).get().saturating_sub(Duration::from_millis(1))).await;
    assert_eq!(queue.status(id), Some(JobStatus::Pending { leased: false }), "just before the deadline");
    advance(Duration::from_millis(1)).await;
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Expired, failure, .. }) if failure == reason);
    assert_ne!(queue.send(order), id, "a later order under the same key");
    Ok(())
}

#[rstest]
#[case::before_any_worker_came(false)]
#[case::while_a_worker_held_it_unread(true)]
#[tokio::test(start_paused = true)]
async fn a_job_that_expires_before_a_handler_had_it_counts_no_attempt(#[case] is_leased: bool) -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let id = queue.send(NewJob::new(&7)?.with_deadline(seconds(10)));
    let worker = queue.worker(worker_config());
    if is_leased {
        let mut polling = std::pin::pin!(worker.poll(1));
        assert!(cancel_after(0, polling.as_mut()).await.is_none(), "the poll answered before the job was leased");
        while queue.status(id) == Some(JobStatus::Pending { leased: false }) {
            tokio::task::yield_now().await;
        }
    }
    sleep(seconds(10).get()).await;
    assert!(timeout(LEASE, worker.poll(1)).await.is_err(), "a handler got a job past its deadline");
    let letters = queue.dead_letters(NonZero::<u16>::MAX.into());
    assert_eq!(letters.iter().map(|letter| (letter.id, letter.cause, letter.attempt)).collect::<Vec<_>>(), [(id, DeadLetterCause::Expired, 0)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_replayed_job_gets_the_whole_length_of_its_deadline_again() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let id = queue.send(NewJob::new(&7)?.with_deadline(seconds(10)));
    let worker = queue.worker(worker_config());
    let first = work(&worker).await?;
    let length = first.envelope().deadline.map(|deadline| deadline.duration_since(first.envelope().enqueued).unsigned_abs());
    assert_eq!(length, Some(seconds(10).get()), "the deadline that the envelope states");
    first.complete(Outcome::Failed { reason: None }).await?;
    advance(seconds(60).get()).await;
    let letters = queue.dead_letters(NonZero::<u16>::MIN.into());
    assert_eq!(letters.iter().map(|letter| queue.replay(letter.occurrence())).collect::<Vec<_>>(), [Replay::Queued]);
    advance(seconds(9).get()).await;
    let again = work(&worker).await?;
    assert_eq!((again.envelope().lease.id, again.envelope().lease.attempt), (id, NonZero::<u32>::MIN));
    again.complete(Outcome::Retry { delay: None, reason: None }).await?;
    advance(seconds(1).get()).await;
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Expired, .. }));
    Ok(())
}

// --- [REPLICAS]

#[tokio::test(start_paused = true)]
async fn replicas_send_each_missed_time_once() -> Result<(), Failed> { replicas_send_missed_times_once(&MemoryQueue::new(PositiveDuration::week())).await }

#[tokio::test(start_paused = true)]
async fn started_runs_stay_with_their_version_and_new_jobs_go_to_any_worker() -> Result<(), Failed> {
    runs_stay_with_their_version_while_one_of_its_workers_lives(&MemoryQueue::new(PositiveDuration::week())).await
}

#[tokio::test(start_paused = true)]
async fn a_run_pinned_to_a_version_waits_for_it_alone() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let id = queue.send(NewJob::new(&7)?);
    let [former, chosen] = ["v1", "v2"].map(|version| queue.worker(WorkerConfig { version: Some(version.to_owned()), ..worker_config() }));
    work(&former).await?.complete(Outcome::Retry { delay: Some(Duration::ZERO), reason: None }).await?;
    assert_eq!([queue.route_to_version("v2"), queue.route_to_version("v2")], [1, 0], "a started job changes its version once");
    assert!(timeout(LEASE * 4, former.poll(1)).await.is_err(), "the run went to another version");
    assert_eq!(work(&chosen).await?.envelope().lease.id, id);
    Ok(())
}
