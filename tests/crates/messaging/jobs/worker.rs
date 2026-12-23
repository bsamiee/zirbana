use core::assert_matches;
use core::num::NonZero;
use core::task::{Context, Waker};
use core::time::Duration;
use std::sync::Arc;
use std::task::Wake;

use rstest::rstest;
use tokio::sync::Notify;
use tokio::time::{self, Instant};
use zirbana_jobs::dead_letters::DeadLetterCause;
use zirbana_jobs::{
    Attempts, Cancellation, CancellationReason, HandlerRequest, JobsError, Lease, MemoryQueue, NewJob, Outcome, Poll, PositiveDuration, RetryPolicy, Shutdown, Worker, WorkerConfig, WorkerEvent,
};
use zirbana_jobs_tests::{Failed, ONE, completed, work};

// --- [FIXTURES] ------------------------------------------------------------------------

const NONE: Poll = Poll { slots: 0 };

async fn answer(worker: &Worker, poll: Poll) -> Result<WorkerEvent, Failed> {
    let bound = Duration::from_secs(150);
    Ok(time::timeout(bound, worker.poll(poll)).await.map_err(|source| Failed::Deadline { operation: "poll for cancellation or shutdown", bound, source })??)
}

#[track_caller]
fn assert_cancel(answer: WorkerEvent, lease: &Lease, reason: CancellationReason) {
    assert_matches!(answer, WorkerEvent::Cancel(Cancellation { lease: reported, reason: why }) if &reported == lease && why == reason, "expected {reason:?} for {lease:?}");
}

#[derive(Default)]
struct Woken(Notify);

impl Wake for Woken {
    fn wake(self: Arc<Self>) { self.0.notify_one(); }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RETRIES]

#[tokio::test(start_paused = true)]
async fn implicit_retry_doubles_until_the_cap_and_explicit_delay_can_exceed_it() -> Result<(), Failed> {
    let start = Instant::now();
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig {
        retry: RetryPolicy { cap: const { PositiveDuration::new(Duration::from_secs(2)).unwrap() }, attempts: const { Attempts::new(70).unwrap() }, ..RetryPolicy::default() },
        ..WorkerConfig::default()
    });
    let id = queue.send(NewJob::new(&73)?);
    let implicit = Outcome::Retry { delay: None };
    let explicit = Outcome::Retry { delay: PositiveDuration::new(Duration::from_secs(3)) };
    let delivery = async |outcome| {
        let held = work(&worker).await?;
        assert_eq!((&held.lease.id, held.decode::<u32>()?), (&id, 73), "the retry preserves its job and payload");
        let read = (held.lease.attempt.get(), start.elapsed());
        completed(&worker, &held, outcome).await?;
        Ok::<_, Failed>(read)
    };
    assert_eq!(
        [delivery(implicit).await?, delivery(implicit).await?, delivery(implicit).await?, delivery(explicit).await?, delivery(implicit).await?],
        [(1, 0), (2, 1), (3, 3), (4, 5), (5, 8)].map(|(attempt, second)| (attempt, Duration::from_secs(second))),
        "implicit delays are 1 s, 2 s, and capped at 2 s, then an explicit delay of 3 s",
    );
    for attempt in 6..67 {
        let elapsed = Duration::from_secs(8 + 2 * u64::from(attempt - 5));
        assert_eq!(delivery(implicit).await?, (attempt, elapsed), "capped backoff survives attempt {attempt}");
    }
    assert_eq!(delivery(Outcome::Completed).await?, (67, Duration::from_secs(132)), "an attempt past 64 doublings still completes");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn timeout_cancels_a_handler_and_the_lease_remains_held_until_expiry() -> Result<(), Failed> {
    let lease = Duration::from_secs(12);
    let timeout = Duration::from_secs(4);
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig { timeout: PositiveDuration::new(timeout), lease: PositiveDuration::new(lease), ..WorkerConfig::default() });
    let start = Instant::now();
    let inside_id = queue.send(NewJob::new(&73)?);
    let lapsing_id = queue.send(NewJob::new(&74)?);
    let (inside, lapsing) = (work(&worker).await?, work(&worker).await?);
    assert_eq!((&inside.lease.id, &lapsing.lease.id), (&inside_id, &lapsing_id), "the two jobs are held before timing out");
    let cancelled = [answer(&worker, NONE).await?, answer(&worker, NONE).await?];
    assert_eq!(start.elapsed(), timeout, "both handlers are cancelled at their shared timeout");
    let mut cancellations = cancelled.each_ref().map(|answer| match answer {
        WorkerEvent::Cancel(Cancellation { lease: expired, reason: CancellationReason::Timeout }) => Some(&expired.delivery),
        WorkerEvent::Work(_) | WorkerEvent::Cancel(_) | WorkerEvent::Shutdown => None,
    });
    cancellations.sort_unstable();
    let mut expected = [Some(&inside.lease.delivery), Some(&lapsing.lease.delivery)];
    expected.sort_unstable();
    assert_eq!(cancellations, expected, "timeouts identify both deliveries exactly once");

    time::sleep_until(start + lease - Duration::from_millis(1)).await;
    completed(&worker, &inside, Outcome::Failed).await?;
    time::sleep_until(start + lease).await;
    let refused = worker.handle(HandlerRequest::Step { id: lapsing_id.clone(), delivery: lapsing.lease.delivery.clone(), name: "charge".to_owned(), result: None }).await;
    assert_matches!(
        refused,
        Err(JobsError::LeaseLost { id, delivery }) if id == lapsing_id && delivery == lapsing.lease.delivery,
        "a lapsed delivery cannot write journal state",
    );
    assert_matches!(
        completed(&worker, &lapsing, Outcome::Failed).await,
        Err(JobsError::LeaseLost { id, delivery }) if id == lapsing_id && delivery == lapsing.lease.delivery,
        "a lapsed delivery cannot settle",
    );
    let again = work(&worker).await?;
    assert_eq!((&again.lease.id, again.lease.attempt.get(), start.elapsed()), (&lapsing_id, 2, lease), "only the abandoned job becomes ready at lease expiry");
    assert_ne!(again.lease.delivery, lapsing.lease.delivery, "redelivery owns a fresh lease");
    completed(&worker, &again, Outcome::Completed).await?;
    assert_matches!(queue.dead_letters(NonZero::<u16>::MAX).as_slice(), [letter] if letter.id == inside_id && letter.cause == DeadLetterCause::Failed, "the settlement inside the lease still applies");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repeated_lease_expiry_buries_exhausted_work_and_allows_the_next_job() -> Result<(), Failed> {
    let lease = Duration::from_secs(12);
    let timeout = Duration::from_secs(4);
    let worker_config = WorkerConfig {
        timeout: PositiveDuration::new(timeout),
        lease: PositiveDuration::new(lease),
        retry: RetryPolicy { attempts: const { Attempts::new(2).unwrap() }, ..RetryPolicy::default() },
        ..WorkerConfig::default()
    };
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(worker_config);
    let start = Instant::now();
    let exhausted = queue.send(NewJob::new(&73)?);
    let available = const { PositiveDuration::new(Duration::from_secs(25)).unwrap() };
    let behind = queue.send(NewJob::new(&74)?.with_delay(available));
    let abandon = async |attempt, at| {
        let held = work(&worker).await?;
        assert_eq!((&held.lease.id, held.lease.attempt.get(), start.elapsed()), (&exhausted, attempt, at), "each attempt starts at the previous lease's expiry");
        assert_cancel(answer(&worker, NONE).await?, &held.lease, CancellationReason::Timeout);
        assert_eq!(start.elapsed(), at + timeout, "each attempt times out with the same limit");
        Ok::<_, Failed>(())
    };
    abandon(1, Duration::ZERO).await?;
    abandon(2, lease).await?;
    let next = work(&worker).await?;
    assert_eq!((&next.lease.id, start.elapsed()), (&behind, available.get()), "the next due job bypasses exhausted work");
    completed(&worker, &next, Outcome::Completed).await?;
    assert_matches!(
        queue.dead_letters(NonZero::<u16>::MAX).as_slice(),
        [letter] if letter.id == exhausted && letter.attempt.get() == 2 && letter.cause == DeadLetterCause::Attempts && letter.payload.get() == "73",
        "dead letters count only the two deliveries handed to the worker and preserve the exhausted payload",
    );
    Ok(())
}

// --- [POLLS]

#[tokio::test(start_paused = true)]
async fn zero_slots_receive_cancellation_without_taking_ready_work() -> Result<(), Failed> {
    let limit = Duration::from_secs(130);
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig { timeout: PositiveDuration::new(limit), ..WorkerConfig::default() });
    let start = Instant::now();
    let id = queue.send(NewJob::new(&73)?);
    let running = work(&worker).await?;
    let waiting = queue.send(NewJob::new(&74)?);
    assert_eq!(&running.lease.id, &id, "the first job owns the active delivery");
    assert_cancel(answer(&worker, NONE).await?, &running.lease, CancellationReason::Timeout);
    assert_eq!(start.elapsed(), limit, "renewals preserve the running delivery until its timeout");
    let next = work(&worker).await?;
    assert_eq!((&next.lease.id, next.lease.attempt.get()), (&waiting, 1), "the ready job stayed unleased while no slots were open");
    completed(&worker, &next, Outcome::Completed).await?;
    completed(&worker, &running, Outcome::Completed).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn buffered_work_is_cancelled_when_first_handed_after_its_timeout() -> Result<(), Failed> {
    let timeout = Duration::from_secs(2);
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig { timeout: PositiveDuration::new(timeout), ..WorkerConfig::default() });
    let start = Instant::now();
    let first = queue.send(NewJob::new(&73)?);
    let second = queue.send(NewJob::new(&74)?);
    let initial = match answer(&worker, Poll { slots: 2 }).await? {
        WorkerEvent::Work(envelope) => Ok(envelope),
        other @ (WorkerEvent::Cancel(_) | WorkerEvent::Shutdown) => Err(Failed::Unworked(Box::new(other))),
    }?;
    assert_eq!(&initial.lease.id, &first, "the first slot takes the older send");
    completed(&worker, &initial, Outcome::Completed).await?;
    let at = start + timeout + Duration::from_secs(1);
    let handing = async {
        time::sleep_until(at).await;
        work(&worker).await
    };
    let (cancel, held) = tokio::join!(answer(&worker, NONE), handing);
    let held = held?;
    assert_eq!((&held.lease.id, held.lease.attempt.get(), Instant::now()), (&second, 1, at), "the second slot remains buffered past its timeout");
    assert_cancel(cancel?, &held.lease, CancellationReason::Timeout);
    completed(&worker, &held, Outcome::Completed).await?;
    Ok(())
}

#[rstest]
#[case::before_timeout(Duration::from_secs(1))]
#[case::after_timeout(Duration::from_secs(3))]
#[tokio::test(start_paused = true)]
async fn dropping_a_poll_preserves_only_the_lease_that_was_answered(#[case] unread_for: Duration) -> Result<(), Failed> {
    let lease = Duration::from_secs(12);
    let limit = Duration::from_secs(2);
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig { timeout: PositiveDuration::new(limit), lease: PositiveDuration::new(lease), ..WorkerConfig::default() });
    let id = queue.send(NewJob::new(&73)?);
    {
        let mut dropped = core::pin::pin!(worker.poll(ONE));
        assert_matches!(dropped.as_mut().poll(&mut Context::from_waker(Waker::noop())), core::task::Poll::Pending, "the first poll was dropped before an answer")
    };
    time::sleep(Duration::from_secs(4)).await;
    let leased_at = Instant::now();
    let answered = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&answered));
    {
        let mut unread = core::pin::pin!(worker.poll(ONE));
        assert_matches!(unread.as_mut().poll(&mut Context::from_waker(&waker)), core::task::Poll::Pending, "the second poll yields until its answer arrives");
        let bound = Duration::from_secs(1);
        time::timeout(bound, answered.0.notified()).await.map_err(|source| Failed::Deadline { operation: "wake an unread work poll", bound, source })?;
        time::sleep_until(leased_at + unread_for).await
    };

    match unread_for.cmp(&limit) {
        core::cmp::Ordering::Less => {
            let restored = work(&worker).await?;
            assert_eq!((&restored.lease.id, restored.lease.attempt.get()), (&id, 1), "the unanswered poll spent no attempt and the unread answer is reusable");
            assert_cancel(answer(&worker, NONE).await?, &restored.lease, CancellationReason::Timeout);
            assert_eq!(leased_at.elapsed(), limit, "rehanding a delivery keeps its original timeout");
            completed(&worker, &restored, Outcome::Completed).await?;
        }
        core::cmp::Ordering::Equal | core::cmp::Ordering::Greater => {
            let cancelled = answer(&worker, ONE).await?;
            let restored = work(&worker).await?;
            assert_matches!(
                cancelled,
                WorkerEvent::Cancel(Cancellation { lease: expired, reason: CancellationReason::Timeout }) if expired.id == id
                        && expired.attempt.get() == 1 && expired.delivery != restored.lease.delivery,
                "dropping the unread timed-out answer still delivers its cancellation",
            );
            assert_eq!((&restored.lease.id, restored.lease.attempt.get(), leased_at.elapsed()), (&id, 2, lease), "the timed-out delivery is issued again only at its lease expiry");
            completed(&worker, &restored, Outcome::Completed).await?;
        }
    }
    Ok(())
}

// --- [SHUTDOWN]

#[tokio::test(start_paused = true)]
async fn the_first_shutdown_grace_releases_a_running_delivery_to_another_worker() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let start = Instant::now();
    let id = queue.send(NewJob::new(&73)?);
    let running = work(&worker).await?;
    time::sleep(Duration::from_secs(1)).await;
    let grace = const { PositiveDuration::new(Duration::from_secs(5)).unwrap() };
    worker.shutdown(Shutdown { grace_period: grace });
    worker.shutdown(Shutdown { grace_period: const { PositiveDuration::new(Duration::from_secs(1)).unwrap() } });
    assert_cancel(answer(&worker, NONE).await?, &running.lease, CancellationReason::Shutdown);
    assert_eq!(start.elapsed(), Duration::from_secs(1) + grace.get(), "the first shutdown grace governs cancellation");
    assert_matches!((answer(&worker, ONE).await?, answer(&worker, ONE).await?), (WorkerEvent::Shutdown, WorkerEvent::Shutdown), "later polls also end");
    assert_matches!(completed(&worker, &running, Outcome::Failed).await, Err(JobsError::WorkerStopped { source: None }), "the ended worker cannot settle");
    let replacement = queue.worker(WorkerConfig::default());
    let released = work(&replacement).await?;
    assert_eq!((&released.lease.id, released.lease.attempt.get()), (&id, 2), "another worker can immediately take the released job");
    assert_ne!(released.lease.delivery, running.lease.delivery, "shutdown invalidates the former delivery");
    completed(&replacement, &released, Outcome::Completed).await?;
    Ok(())
}

#[rstest]
#[case::running(None, Duration::from_secs(5))]
#[case::cancelled(Some(Duration::from_secs(10)), Duration::from_secs(12))]
#[tokio::test(start_paused = true)]
async fn settling_during_grace_ends_the_worker_before_its_deadline(#[case] timeout: Option<Duration>, #[case] settles: Duration) -> Result<(), Failed> {
    let start = Instant::now();
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig { timeout: timeout.and_then(PositiveDuration::new), ..WorkerConfig::default() });
    let id = queue.send(NewJob::new(&73)?);
    let running = work(&worker).await?;
    let outcome = match timeout {
        Some(limit) => {
            assert_cancel(answer(&worker, NONE).await?, &running.lease, CancellationReason::Timeout);
            assert_eq!(start.elapsed(), limit, "the handler is cancelled before shutdown");
            time::sleep_until(start + limit + Duration::from_secs(1)).await;
            Outcome::Failed
        }
        None => Outcome::Completed,
    };
    worker.shutdown(Shutdown { grace_period: const { PositiveDuration::new(Duration::from_secs(20)).unwrap() } });
    let completing = async {
        time::sleep_until(start + settles).await;
        completed(&worker, &running, outcome).await
    };
    let (ended, settled) = tokio::join!(answer(&worker, NONE), completing);
    settled?;
    assert_matches!(ended?, WorkerEvent::Shutdown, "settlement ends the open poll");
    assert_eq!(start.elapsed(), settles, "shutdown ends when the active delivery settles");
    assert_eq!(
        queue.dead_letters(NonZero::<u16>::MAX).iter().map(|letter| (&letter.id, letter.cause)).collect::<Vec<_>>(),
        timeout.map(|_| (&id, DeadLetterCause::Failed)).into_iter().collect::<Vec<_>>(),
        "grace preserves the actual settlement of both running and previously cancelled handlers",
    );
    Ok(())
}
