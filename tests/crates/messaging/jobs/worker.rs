use core::cell::{Cell, RefCell};
use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, future::pending, num::NonZero, pin::pin, time::Duration};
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
use zirbana_jobs::{CancellationReason, DeadLetterCause, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Postgres, Settlement, WorkerConfig};
use zirbana_jobs_tests::{Failed, work};

use crate::{GRACE, LEASE, ONE_SLOT, queued_job, seconds, worker_config};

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
async fn retries_back_off_until_attempts_run_out(#[case] failure: HandlerFailure, #[case] starts: [u64; 4], #[case] reason: &str) -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (opened, seen) = (Instant::now(), RefCell::new(Vec::new()));
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(3)), ..worker_config() });
    let exhausted = async {
        while queue.dead_letters(NonZero::<u16>::MAX.into()).is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
    };
    let run = worker.run(ONE_SLOT, exhausted, async |delivery| {
        seen.borrow_mut().push((delivery.envelope().lease.attempt.get(), opened.elapsed().as_secs()));
        match failure {
            HandlerFailure::Retry => Outcome::Retry { delay: None, reason: Some("card declined".to_owned()) },
            HandlerFailure::Panic => resume_unwind(Box::new("the handler failed")),
            HandlerFailure::Timeout => pending().await,
        }
    });
    run.await?;
    assert_eq!(seen.into_inner(), (1..).zip(starts).collect::<Vec<_>>(), "the start of each attempt");
    assert_eq!(queue.dead_letters(NonZero::<u16>::MAX.into()).iter().map(|letter| (letter.id, letter.cause, letter.failure.as_deref())).collect::<Vec<_>>(), [(
        id,
        DeadLetterCause::Attempts,
        Some(reason)
    )]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn slots_limit_concurrent_handlers() -> Result<(), Failed> {
    let (queue, opened, stop) = (MemoryQueue::new(PositiveDuration::week()), Instant::now(), Notify::new());
    let (running, peak, remaining) = (Cell::new(0), Cell::new(0), Cell::new(10));
    for number in 0..remaining.get() {
        let _id = queue.send(NewJob::new(&number)?);
    }
    let run = queue.worker(worker_config()).run(const { NonZero::new(4).unwrap() }, stop.notified(), async |_| {
        running.update(|count| count + 1);
        peak.set(peak.get().max(running.get()));
        sleep(Duration::from_secs(1)).await;
        running.update(|count| count - 1);
        remaining.update(|count| count - 1);
        (remaining.get() == 0).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((peak.get(), opened.elapsed().as_secs()), (4, 3), "ten jobs of a second each through four slots");
    Ok(())
}

// --- [LEASES]

#[tokio::test(start_paused = true)]
async fn renewal_keeps_a_running_job_on_one_worker() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let [holder, other] = [(); 2].map(|()| queue.worker(worker_config()));
    let held = work(&holder).await?;
    assert!(timeout(LEASE * 20, other.poll(1)).await.is_err(), "another worker took a job whose holder is alive");
    held.complete(Outcome::Completed).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_paused_worker_keeps_an_expired_lease_until_reassignment() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let (attempts, started, stop) = (RefCell::new(Vec::new()), Notify::new(), Notify::new());
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        started.notify_one();
        attempts.borrow_mut().push(delivery.envelope().lease.attempt.get());
        sleep(LEASE * 3).await;
        stop.notify_one();
        Outcome::Completed
    });
    let suspended = async {
        started.notified().await;
        advance(LEASE * 2).await;
    };
    let (ran, ()) = tokio::join!(run, suspended);
    ran?;
    assert_eq!((attempts.into_inner(), queue.dead_letters(NonZero::<u16>::MAX.into()).len()), (vec![1], 0), "the store alone says that a lease is lost");
    Ok(())
}

// --- [CANCELLATION]

#[rstest]
#[case::finishing_after_its_timeout(CancellationReason::Timeout, 1, None)]
#[case::finishing_after_its_deadline(CancellationReason::Expired, 1, None)]
#[case::finishing_after_a_shutdown(CancellationReason::Shutdown, 1, None)]
#[case::outstaying_its_timeout(CancellationReason::Timeout, 60, Some(2))]
#[case::outstaying_its_deadline(CancellationReason::Expired, 60, None)]
#[case::outstaying_a_shutdown(CancellationReason::Shutdown, 60, Some(1))]
#[tokio::test(start_paused = true)]
async fn cancellation_allows_handlers_to_finish_during_grace(#[case] reason: CancellationReason, #[case] needs: u64, #[case] returned: Option<u32>) -> Result<(), Failed> {
    let (queue, limit) = (MemoryQueue::new(PositiveDuration::week()), seconds(2));
    let id = queue.send(NewJob::new(&1)?.with_deadline(if reason == CancellationReason::Expired { limit } else { PositiveDuration::week() }));
    let worker = queue.worker(WorkerConfig { timeout: (reason == CancellationReason::Timeout).then_some(limit), ..worker_config() });
    let (cancelled, started, ended) = (Cell::new(None), Notify::new(), Notify::new());
    let stop = if reason == CancellationReason::Shutdown { &started } else { &ended };
    let run = worker.run(ONE_SLOT, stop.notified(), async |delivery| {
        let _ending = core::mem::DropGuard::new(&ended, Notify::notify_one);
        started.notify_one();
        cancelled.set(Some(delivery.cancellation().cancelled().await));
        sleep(Duration::from_secs(needs)).await;
        Outcome::Completed
    });
    let opened = Instant::now();
    run.await?;
    let begins = if reason == CancellationReason::Shutdown { Duration::ZERO } else { limit.get() };
    assert_eq!((cancelled.get(), opened.elapsed()), (Some(reason), begins + GRACE.min(Duration::from_secs(needs))), "the reason, and the end of the worker");
    let next = queue.worker(worker_config());
    let next_attempt = timeout(Duration::from_secs(5), work(&next)).await.ok().transpose()?.map(|delivery| delivery.envelope().lease.attempt.get());
    assert_eq!(next_attempt, returned, "the attempt another worker makes");
    let ended = queue.dead_letters(NonZero::<u16>::MAX.into()).iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>();
    let expected = (reason == CancellationReason::Expired && GRACE < Duration::from_secs(needs)).then_some((id, DeadLetterCause::Expired));
    assert_eq!(ended, expected.into_iter().collect::<Vec<_>>(), "dead letters");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn losing_the_lease_leaves_a_handler_that_watches_for_it_its_grace_period() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (stop, ended) = (Notify::new(), Cell::new(None));
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |delivery| {
        let cancellation = delivery.cancellation();
        assert!(queue.cancel(id), "the job of this handler is open");
        let reason = cancellation.cancelled().await;
        sleep(GRACE / 2).await;
        ended.set(Some((reason, cancellation.reason())));
        stop.notify_one();
        Outcome::Completed
    });
    timeout(LEASE * 2, run).await??;
    assert_eq!(ended.get(), Some((CancellationReason::Lost, Some(CancellationReason::Lost))), "the cleanup that follows a lost lease");
    Ok(())
}

#[rstest]
#[case::while_it_runs(false, 2, 1)]
#[case::while_it_drains(true, 1, 0)]
#[tokio::test(start_paused = true)]
async fn a_delivery_dropped_without_an_outcome_ends_its_attempt(#[case] drains: bool, #[case] attempt: u32, #[case] after: u64) -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (worker, opened) = (queue.worker(worker_config()), Instant::now());
    let delivery = work(&worker).await?;
    drains.then(|| worker.shutdown());
    let mut activity = worker.activity();
    activity.wait_for(|activity| activity.draining.is_some() == drains).await.map_err(|_stopped| Failed::Stopped)?;
    drop(delivery);
    let next = queue.worker(worker_config());
    let returned = work(&next).await?.envelope().lease;
    assert_eq!((returned.id, returned.attempt.get(), opened.elapsed()), (id, attempt, Duration::from_secs(after)), "the next attempt, and when it starts");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn handlers_by_hand_end_as_those_of_a_running_worker_do() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(3)), ..worker_config() });
    let opened = Instant::now();
    let hung = work(&worker).await?.handle(async |_| pending::<Outcome>().await).await?;
    assert_eq!((hung, opened.elapsed()), (Settlement::Recorded, seconds(3).get()), "a handler that hangs is dropped at its timeout");
    let panicked = work(&worker).await?.handle(async |_| -> Outcome { resume_unwind(Box::new("the handler failed")) }).await?;
    assert_eq!((panicked, queue.status(id)), (Settlement::Recorded, Some(JobStatus::Pending { leased: false })), "a panic is retried");
    let patient = queue.worker(worker_config());
    let delivery = work(&patient).await?;
    assert_eq!(delivery.envelope().lease.attempt.get(), 3, "both handlers spent their attempt");
    assert!(queue.cancel(id), "the job is open");
    let lost = delivery.handle(async |delivery| {
        delivery.cancellation().cancelled().await;
        Outcome::Completed
    });
    let lost = lost.await;
    assert_matches!(lost, Err(JobsError::LeaseLost { id: job, .. }) if job == id);
    Ok(())
}

#[rstest]
#[case::until_it_returns(3, false, 3)]
#[case::until_its_timeout(60, false, 5)]
#[case::until_the_grace_period_of_a_drain_ends(60, true, 4)]
#[tokio::test(start_paused = true)]
async fn a_handler_that_completed_its_job_goes_on(#[case] needs: u64, #[case] drains: bool, #[case] ends: u64) -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (completed, ended, opened) = (Notify::new(), Notify::new(), Instant::now());
    let (answer, is_finished) = (RefCell::new(None), Cell::new(false));
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(5)), ..worker_config() });
    let stop = if drains { &completed } else { &ended };
    let run = worker.run(ONE_SLOT, stop.notified(), async |delivery| {
        let _ending = core::mem::DropGuard::new(&ended, Notify::notify_one);
        answer.replace(Some(delivery.complete(Outcome::Completed).await));
        completed.notify_one();
        sleep(Duration::from_secs(needs)).await;
        is_finished.set(true);
    });
    run.await?;
    assert_matches!(answer.into_inner(), Some(Ok(())), "what the handler learned of its completion");
    assert_eq!((is_finished.get(), opened.elapsed()), (needs == ends, Duration::from_secs(ends)), "whether the handler reached its end, and when it was over");
    assert_matches!(queue.status(id), Some(JobStatus::Completed { .. }));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn activity_counts_slots_settled_attempts_and_the_time_of_every_handler() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let sent = [(); 3].map(|()| NewJob::new(&2).map(|job| queue.send(job))).into_iter().collect::<Result<Vec<_>, _>>()?;
    let (worker, stop, seen) = (queue.worker(worker_config()), Notify::new(), Cell::new(None));
    let activity = worker.activity();
    let run = worker.run(const { NonZero::new(2).unwrap() }, stop.notified(), async |delivery| {
        sleep(Duration::from_secs(delivery.envelope().decode().unwrap_or_default())).await;
        (Some(&delivery.envelope().lease.id) == sent.last()).then(|| stop.notify_one());
        Outcome::Completed
    });
    let halfway = async {
        sleep(Duration::from_secs(1)).await;
        let current = activity.borrow();
        seen.set(Some((current.slots, current.settled, current.handling.len(), current.handling_time(Instant::now()))));
    };
    let (ran, ()) = tokio::join!(run, halfway);
    ran?;
    assert_eq!(seen.get(), Some((2, 0, 2, Duration::from_secs(2))), "two handlers after a second each");
    let last = activity.borrow();
    assert_eq!((last.settled, last.handled, last.handling.len()), (3, Duration::from_secs(6), 0), "three jobs of two seconds each");
    Ok(())
}

#[rstest]
#[case::settled(Some(1), 1)]
#[case::unsettled(None, 4)]
#[tokio::test(start_paused = true)]
async fn repeated_shutdown_keeps_the_first_grace_deadline(#[case] settles: Option<u64>, #[case] ends: u64) -> Result<(), Failed> {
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
async fn a_late_timeout_notice_cannot_restart_handler_grace() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let (running, stopped, cancelled) = (Notify::new(), Notify::new(), Cell::new(None));
    let limit = seconds(1);
    let worker = queue.worker(WorkerConfig { timeout: Some(limit), ..worker_config() });
    let started = Instant::now();
    let run = worker.run(ONE_SLOT, stopped.notified(), async |delivery| {
        let _handler = core::mem::DropGuard::new(&stopped, Notify::notify_one);
        running.notify_one();
        cancelled.set(Some(delivery.cancellation().cancelled().await));
        pending::<Outcome>().await
    });
    let deadline = limit.get() + GRACE;
    let delayed = async {
        running.notified().await;
        advance(deadline).await;
    };
    let (ran, ()) = tokio::join!(run, delayed);
    ran?;
    assert_eq!((cancelled.get(), started.elapsed()), (Some(CancellationReason::Timeout), deadline));
    let next = queue.worker(worker_config());
    let retry = work(&next).await?;
    assert_eq!((retry.envelope().lease.id, retry.envelope().lease.attempt.get()), (id, 2));
    retry.complete(Outcome::Completed).await?;
    next.close().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_timeout_before_the_drain_deadline_consumes_the_attempt() -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(1)), ..worker_config() });
    let held = work(&worker).await?;
    let first = held.envelope().lease;
    let mut activity = worker.activity();
    worker.shutdown();
    activity.wait_for(|activity| activity.draining.is_some()).await.map_err(|_stopped| Failed::Stopped)?;
    let ((), late) = tokio::join!(biased; advance(GRACE), held.complete(Outcome::Completed));
    assert_matches!(late, Err(JobsError::LeaseLost { id, delivery }) if (id, delivery) == (first.id, first.delivery));
    worker.close().await?;
    let next = queue.worker(worker_config());
    let retried = work(&next).await?;
    assert_eq!((retried.envelope().lease.id, retried.envelope().lease.attempt), (first.id, first.attempt.saturating_add(1)));
    retried.complete(Outcome::Completed).await?;
    next.close().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_poll_cannot_hand_out_work_after_shutdown() -> Result<(), Failed> {
    let (queue, id) = queued_job()?;
    let worker = queue.worker(worker_config());
    let mut polling = Box::pin(worker.poll(1));
    assert!(cancel_after(0, polling.as_mut()).await.is_none(), "the poll answered before the job was leased");
    while queue.status(id) == Some(JobStatus::Pending { leased: false }) {
        tokio::task::yield_now().await;
    }
    drop(polling);
    worker.shutdown();
    assert!(worker.poll(0).await?.is_none(), "a stopped worker handed out a job");
    let other = queue.worker(worker_config());
    let returned = work(&other).await?;
    assert_eq!((returned.envelope().lease.id, returned.envelope().lease.attempt), (id, NonZero::<u32>::MIN));
    returned.complete(Outcome::Completed).await?;
    other.close().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn dropping_a_poll_preserves_jobs_and_attempts() -> Result<(), Failed> {
    for polls in 0.. {
        let queue = MemoryQueue::new(PositiveDuration::week());
        let mut waiting = vec![queue.send(NewJob::new(&1)?), queue.send(NewJob::new(&2)?)];
        let worker = queue.worker(worker_config());
        let mut polled = cancel_after(polls, worker.poll(1)).await.transpose()?.flatten();
        let is_answered = polled.is_some();
        for _ in 0..waiting.len() {
            let delivery = match polled.take() {
                Some(delivery) => delivery,
                None => work(&worker).await?,
            };
            assert_eq!(delivery.envelope().lease.attempt.get(), 1, "a dropped poll spends no attempt, after {polls} polls");
            waiting.retain(|id| *id != delivery.envelope().lease.id);
        }
        assert!(waiting.is_empty(), "{waiting:?} were never handed over, after {polls} polls");
        if is_answered {
            assert!(polls > 0, "the poll never waited");
            break;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn dropping_a_completion_still_settles_the_job() -> Result<(), Failed> {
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
async fn handlers_continue_the_sender_trace() -> Result<(), Failed> {
    set_text_map_propagator(TraceContextPropagator::new());
    tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(SdkTracerProvider::builder().build().tracer("jobs"))).init();
    let trace = || Span::current().context().span().span_context().trace_id();
    let (queue, stop, handled) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), Cell::new(TraceId::INVALID));
    let (_, sent) = tracing::info_span!("send").in_scope(|| NewJob::new(&1).map(|job| (queue.send(job), trace())))?;
    let run = queue.worker(worker_config()).run(ONE_SLOT, stop.notified(), async |_| {
        handled.set(trace());
        stop.notify_one();
        Outcome::Completed
    });
    run.await?;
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
