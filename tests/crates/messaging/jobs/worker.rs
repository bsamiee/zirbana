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
use zirbana_faults::abandoned;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{CancellationReason, DeadLetterCause, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Postgres, WorkerConfig};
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
        while queue.dead_letters(NonZero::<u16>::MAX).is_empty() {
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
    assert_eq!(queue.dead_letters(NonZero::<u16>::MAX).iter().map(|letter| (letter.id, letter.cause, letter.failure.as_deref())).collect::<Vec<_>>(), [(id, DeadLetterCause::Attempts, Some(reason))]);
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
    assert_eq!((attempts.into_inner(), queue.dead_letters(NonZero::<u16>::MAX).len()), (vec![1], 0), "the store alone says that a lease is lost");
    Ok(())
}

// --- [CANCELLATION]

#[rstest]
#[case::finishing_after_its_timeout(CancellationReason::Timeout, 1, None)]
#[case::finishing_after_a_shutdown(CancellationReason::Shutdown, 1, None)]
#[case::outstaying_its_timeout(CancellationReason::Timeout, 60, Some(2))]
#[case::outstaying_a_shutdown(CancellationReason::Shutdown, 60, Some(1))]
#[tokio::test(start_paused = true)]
async fn cancellation_allows_handlers_to_finish_during_grace(#[case] reason: CancellationReason, #[case] needs: u64, #[case] returned: Option<u32>) -> Result<(), Failed> {
    let (queue, _) = queued_job()?;
    let worker = queue.worker(WorkerConfig { timeout: (reason == CancellationReason::Timeout).then_some(seconds(2)), ..worker_config() });
    let (cancelled, started, ended) = (Cell::new(None), Notify::new(), Notify::new());
    let stop = if reason == CancellationReason::Shutdown { &started } else { &ended };
    let run = worker.run(ONE_SLOT, stop.notified(), async |delivery| {
        let _ending = core::mem::DropGuard::new(&ended, Notify::notify_one);
        started.notify_one();
        cancelled.set(cancelled.get().or(Some(delivery.cancelled().await)));
        sleep(Duration::from_secs(needs)).await;
        Outcome::Completed
    });
    let opened = Instant::now();
    run.await?;
    let begins = if reason == CancellationReason::Timeout { Duration::from_secs(2) } else { Duration::ZERO };
    assert_eq!((cancelled.get(), opened.elapsed()), (Some(reason), begins + GRACE.min(Duration::from_secs(needs))), "the reason, and the end of the worker");
    let next = queue.worker(worker_config());
    let next_attempt = timeout(Duration::from_secs(5), work(&next)).await.ok().transpose()?.map(|delivery| delivery.envelope().lease.attempt.get());
    assert_eq!(next_attempt, returned, "the attempt another worker makes");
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
        if settles.is_some() { held.complete(Outcome::Completed).await } else { Ok(()) }
    };
    let ending = async {
        assert!(worker.poll(1).await?.is_none(), "a draining worker handed out another job");
        Ok::<_, JobsError>(opened.elapsed().as_secs())
    };
    let (settled, ended) = tokio::join!(settling, ending);
    settled?;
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
        cancelled.set(Some(delivery.cancelled().await));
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
    let mut draining = worker.draining();
    worker.shutdown();
    draining.changed().await.map_err(|_| JobsError::WorkerStopped { source: None })?;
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
    assert!(abandoned(0, polling.as_mut()).await.is_none(), "the poll answered before the job was leased");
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
        let mut polled = abandoned(polls, worker.poll(1)).await.transpose()?.flatten();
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
        let is_answered = abandoned(polls, work(&worker).await?.complete(Outcome::Completed)).await.transpose()?.is_some();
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
