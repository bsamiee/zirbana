use core::cell::{Cell, RefCell};
use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, future::pending, mem::DropGuard, num::NonZero, pin::pin, time::Duration};
use std::panic::resume_unwind;

use opentelemetry::global::set_text_map_propagator;
use opentelemetry::trace::{TraceContextExt, TraceId, TracerProvider};
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracerProvider};
use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::time::{Instant, advance, pause, sleep, timeout};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
use zirbana_faults::cancel_after;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{CancellationReason, DeadLetterCause, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;

use crate::{GRACE, LEASE, ONE_SLOT, queued_job, seconds, settle, worker_config};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum HandlerFailure {
    Retry,
    Panic,
    Timeout,
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ATTEMPTS]

#[rstest]
#[case::returned(HandlerFailure::Retry, [0, 1, 3, 5], "card declined")]
#[case::panicked(HandlerFailure::Panic, [0, 1, 3, 5], "panicked: the handler failed")]
#[case::hung_past_its_timeout(HandlerFailure::Timeout, [0, 4, 9, 14], "ran longer than 3s")]
#[tokio::test(start_paused = true)]
async fn retries_back_off_until_attempts_run_out(#[case] handler: HandlerFailure, #[case] starts: [u64; 4], #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let ((queue, id), opened, seen) = (queued_job()?, Instant::now(), RefCell::new(Vec::new()));
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(3)), ..worker_config() });
    let settling = settle(worker, 4, async |delivery| {
        seen.borrow_mut().push((delivery.envelope().lease.attempt.get(), opened.elapsed().as_secs()));
        match handler {
            HandlerFailure::Retry => Outcome::Retry { delay: None, reason: Some("card declined".to_owned()) },
            HandlerFailure::Panic => resume_unwind(Box::new("the handler failed")),
            HandlerFailure::Timeout => pending().await,
        }
    });
    settling.await?;
    assert_eq!(seen.into_inner(), (1..).zip(starts).collect::<Vec<_>>(), "the start of each attempt");
    assert_matches!(queue.status(id), Some(JobStatus::Failed { cause: DeadLetterCause::Attempts, failure: Some(failure), .. }) if failure == reason);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn slots_limit_concurrent_handlers_and_activity_counts_them() -> Result<(), Box<dyn Error>> {
    let (queue, stop) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    for number in 0..10 {
        let _id = queue.send(NewJob::new(&number)?);
    }
    let (worker, opened) = (queue.worker(worker_config()), Instant::now());
    let mut activity = worker.activity();
    let run = worker.run(const { NonZero::new(4).unwrap() }, stop.notified(), async |_| sleep(Duration::from_secs(1)).await);
    let observing = async {
        sleep(Duration::from_millis(500)).await;
        let current = activity.borrow().clone();
        assert_eq!((current.slots, current.settled, current.handling.len(), current.handling_time(Instant::now())), (4, 0, 4, Duration::from_secs(2)), "four handlers after half a second each");
        drop(activity.wait_for(|activity| activity.settled == 10).await);
        stop.notify_one();
    };
    let (ran, ()) = tokio::join!(run, observing);
    ran?;
    assert_eq!((opened.elapsed(), activity.borrow().handled), (Duration::from_secs(3), Duration::from_secs(10)), "ten jobs of a second each through four slots");
    Ok(())
}

// --- [ENDINGS]

#[rstest]
#[case::finishing_after_its_timeout([Some(2), None], CancellationReason::Timeout, 1, 3, None)]
#[case::finishing_after_its_deadline([None, Some(2)], CancellationReason::Expired, 1, 3, None)]
#[case::finishing_after_a_shutdown([None, None], CancellationReason::Shutdown, 1, 1, None)]
#[case::finishing_after_its_lease_was_lost([None, None], CancellationReason::Lost, 1, 6, None)]
#[case::outstaying_its_timeout([Some(2), None], CancellationReason::Timeout, 60, 6, Some(Ok(2)))]
#[case::outstaying_its_deadline([None, Some(2)], CancellationReason::Expired, 60, 6, Some(Err(DeadLetterCause::Expired)))]
#[case::outstaying_a_shutdown([None, None], CancellationReason::Shutdown, 60, 4, Some(Ok(1)))]
#[case::outstaying_a_shutdown_and_its_timeout([Some(2), None], CancellationReason::Shutdown, 60, 4, Some(Ok(2)))]
#[tokio::test(start_paused = true)]
async fn a_cancelled_handler_may_finish_within_its_grace_period(
    #[case] limits: [Option<u64>; 2],
    #[case] reason: CancellationReason,
    #[case] needs: u64,
    #[case] ends: u64,
    #[case] next: Option<Result<u32, DeadLetterCause>>,
) -> Result<(), Box<dyn Error>> {
    let (queue, [timeout, deadline]) = (MemoryQueue::new(PositiveDuration::week()), limits.map(|limit| limit.map(seconds)));
    let id = queue.send(deadline.into_iter().fold(NewJob::new(&1)?, NewJob::with_deadline));
    let (cancelled, started, ended, opened) = (Cell::new(None), Notify::new(), Notify::new(), Instant::now());
    let stop = if reason == CancellationReason::Shutdown { &started } else { &ended };
    let run = queue.worker(WorkerConfig { timeout, ..worker_config() }).run(ONE_SLOT, stop.notified(), async |delivery| {
        let _ending = DropGuard::new(&ended, Notify::notify_one);
        started.notify_one();
        (reason == CancellationReason::Lost).then(|| assert!(queue.cancel(id), "the job of this handler is open"));
        cancelled.set(Some(delivery.cancellation().cancelled().await));
        sleep(Duration::from_secs(needs)).await;
    });
    run.await?;
    assert_eq!((cancelled.get(), opened.elapsed()), (Some(reason), Duration::from_secs(ends)), "the reason, and the end of the worker");
    let left = match queue.status(id) {
        Some(JobStatus::Pending { .. }) => Some(Ok(work(&queue.worker(worker_config())).await?.envelope().lease.attempt.get())),
        Some(JobStatus::Failed { cause, .. }) => Some(Err(cause)),
        Some(JobStatus::Completed { .. } | JobStatus::Cancelled { .. }) | None => None,
    };
    assert_eq!(left, next, "the next attempt, or the cause that ended the job");
    Ok(())
}

#[rstest]
#[case::while_it_runs(false, 2, 1)]
#[case::while_it_drains(true, 1, 0)]
#[tokio::test(start_paused = true)]
async fn a_delivery_dropped_without_an_outcome_ends_its_attempt(#[case] drains: bool, #[case] attempt: u32, #[case] after: u64) -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let (worker, opened) = (queue.worker(worker_config()), Instant::now());
    let (delivery, mut activity) = (work(&worker).await?, worker.activity());
    drains.then(|| worker.shutdown());
    drop(activity.wait_for(|activity| activity.draining.is_some() == drains).await);
    drop(delivery);
    let next = work(&queue.worker(worker_config())).await?.envelope().lease.attempt.get();
    assert_eq!((next, opened.elapsed()), (attempt, Duration::from_secs(after)), "the next attempt, and when it starts");
    Ok(())
}

#[rstest]
#[case::until_it_returns(3, false, 3)]
#[case::until_its_timeout(60, false, 5)]
#[case::until_the_grace_period_of_a_drain_ends(60, true, 4)]
#[tokio::test(start_paused = true)]
async fn a_handler_that_completed_its_job_goes_on(#[case] needs: u64, #[case] drains: bool, #[case] ends: u64) -> Result<(), Box<dyn Error>> {
    let ((queue, id), opened) = (queued_job()?, Instant::now());
    let (completed, ended, is_finished) = (Notify::new(), Notify::new(), Cell::new(false));
    let stop = if drains { &completed } else { &ended };
    let run = queue.worker(WorkerConfig { timeout: Some(seconds(5)), ..worker_config() }).run(ONE_SLOT, stop.notified(), async |delivery| {
        let _ending = DropGuard::new(&ended, Notify::notify_one);
        delivery.complete(Outcome::Completed).await?;
        completed.notify_one();
        sleep(Duration::from_secs(needs)).await;
        is_finished.set(true);
        Ok::<_, JobsError>(())
    });
    run.await?;
    assert_eq!((is_finished.get(), opened.elapsed()), (needs == ends, Duration::from_secs(ends)), "whether the handler reached its end, and when it was over");
    assert_matches!(queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}

#[rstest]
#[case::settled(Some(1), 1)]
#[case::unsettled(None, 4)]
#[tokio::test(start_paused = true)]
async fn repeated_shutdown_keeps_the_first_grace_deadline(#[case] settles: Option<u64>, #[case] ends: u64) -> Result<(), Box<dyn Error>> {
    let (queue, _) = queued_job()?;
    let (worker, opened) = (queue.worker(worker_config()), Instant::now());
    let held = work(&worker).await?;
    worker.shutdown();
    let settling = async {
        sleep(Duration::from_secs(settles.unwrap_or(2))).await;
        worker.shutdown();
        match settles {
            Some(_) => held.complete(Outcome::Completed).await.map(|()| None),
            None => Ok(Some(held)),
        }
    };
    let ending = async {
        assert!(worker.poll(1).await?.is_none(), "a draining worker handed out another job");
        Ok::<_, JobsError>(opened.elapsed().as_secs())
    };
    let (settled, ended) = tokio::join!(settling, ending);
    drop(settled?);
    assert_eq!(ended?, ends, "seconds until the worker ended");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_late_timeout_notice_cannot_restart_handler_grace() -> Result<(), Box<dyn Error>> {
    let ((queue, _), opened, limit) = (queued_job()?, Instant::now(), seconds(1));
    let (running, ended, cancelled) = (Notify::new(), Notify::new(), Cell::new(None));
    let run = queue.worker(WorkerConfig { timeout: Some(limit), ..worker_config() }).run(ONE_SLOT, ended.notified(), async |delivery| {
        let _ending = DropGuard::new(&ended, Notify::notify_one);
        running.notify_one();
        cancelled.set(Some(delivery.cancellation().cancelled().await));
        pending::<Outcome>().await
    });
    let end = limit.get() + GRACE;
    let delayed = async {
        running.notified().await;
        advance(end).await;
    };
    let (ran, ()) = tokio::join!(run, delayed);
    ran?;
    assert_eq!((cancelled.get(), opened.elapsed()), (Some(CancellationReason::Timeout), end), "the reason, and the end of a handler whose worker noticed the timeout late");
    assert_eq!(work(&queue.worker(worker_config())).await?.envelope().lease.attempt.get(), 2, "the next attempt");
    Ok(())
}

// --- [DROPPED_CALLS]

#[rstest]
#[case::to_its_next_poll(false)]
#[case::to_another_worker_once_it_closes(true)]
#[tokio::test(start_paused = true)]
async fn a_dropped_poll_leaves_its_job_untouched(#[case] closes: bool) -> Result<(), Box<dyn Error>> {
    for polls in 0.. {
        let (queue, _) = queued_job()?;
        let worker = queue.worker(worker_config());
        if cancel_after(polls, worker.poll(1)).await.is_some() {
            assert_ne!(polls, 0, "the poll never waited");
            break;
        }
        let next = if closes {
            worker.close().await?;
            queue.worker(worker_config())
        } else {
            worker
        };
        assert_eq!(work(&next).await?.envelope().lease.attempt.get(), 1, "the attempt after a poll dropped at {polls}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dropped_completion_still_settles_the_job() -> Result<(), Box<dyn Error>> {
    for polls in 0.. {
        let (queue, _) = queued_job()?;
        let worker = queue.worker(worker_config());
        let is_answered = cancel_after(polls, work(&worker).await?.complete(Outcome::Completed)).await.transpose()?.is_some();
        assert!(timeout(LEASE * 2, queue.worker(worker_config()).poll(1)).await.is_err(), "the job ran again after {polls} polls");
        if is_answered {
            break;
        }
    }
    Ok(())
}

// --- [TRACES]

#[tokio::test(start_paused = true)]
async fn handlers_continue_the_sender_trace() -> Result<(), Box<dyn Error>> {
    set_text_map_propagator(TraceContextPropagator::new());
    tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(SdkTracerProvider::builder().build().tracer("jobs"))).init();
    let trace = || Span::current().context().span().span_context().trace_id();
    let (queue, handled) = (MemoryQueue::new(PositiveDuration::week()), Cell::new(TraceId::INVALID));
    let (_, sent) = tracing::info_span!("send").in_scope(|| NewJob::new(&1).map(|job| (queue.send(job), trace())))?;
    settle(queue.worker(worker_config()), 1, async |_| handled.set(trace())).await?;
    assert_ne!(sent, TraceId::INVALID, "the send ran inside a recorded span");
    assert_eq!(handled.get(), sent, "the trace of the handler");
    Ok(())
}

// --- [CONNECTIONS]

#[tokio::test]
async fn a_worker_told_to_stop_ends_within_its_grace_period_though_its_database_never_answers() -> Result<(), Box<dyn Error>> {
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(silent.local_addr()?.port());
    let worker = Postgres::new(PgPoolOptions::new().connect_lazy_with(options), Schema::default()).queue("orders".to_owned(), worker_config());
    let stop = Notify::new();
    let mut running = pin!(worker.run(ONE_SLOT, stop.notified(), async |_| Outcome::Completed));
    let _unanswered = tokio::select! {
        early = &mut running => return Err(format!("{early:?} before connecting").into()),
        opened = silent.accept() => opened?,
    };
    pause();
    stop.notify_one();
    Ok(timeout(GRACE, running).await??)
}
