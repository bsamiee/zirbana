use core::cell::{Cell, RefCell};
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::panic::resume_unwind;

use opentelemetry::global::set_text_map_propagator;
use opentelemetry::trace::{TraceContextExt, TraceId, TracerProvider};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use rstest::rstest;
use tokio::sync::Notify;
use tokio::time::{Instant, advance, sleep, timeout};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use zirbana_faults::abandoned;
use zirbana_jobs::{CancellationReason, DeadLetterCause, Delivery, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, RetryPolicy, SignalResult, WorkerConfig, WorkerEvent};
use zirbana_jobs_tests::{Failed, work};

// --- [FIXTURES] ------------------------------------------------------------------------

const ONE: NonZero<u16> = NonZero::<u16>::MIN;
const GRACE: Duration = Duration::from_secs(4);
const LEASE: Duration = Duration::from_secs(10);

const fn seconds(count: u64) -> PositiveDuration {
    match PositiveDuration::new(Duration::from_secs(count)) {
        Some(length) => length,
        None => PositiveDuration::MAX,
    }
}

fn config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: const { NonZero::new(4).unwrap() }, cap: seconds(2), ..RetryPolicy::default() };
    WorkerConfig { lease: seconds(LEASE.as_secs()), grace_period: seconds(GRACE.as_secs()), retry, ..WorkerConfig::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ATTEMPTS]

#[derive(Debug, Clone, Copy)]
enum Failing {
    Returned,
    Panicked,
    Hung,
}

#[rstest]
#[case::returned(Failing::Returned, [0, 1, 3, 5])]
#[case::panicked(Failing::Panicked, [0, 1, 3, 5])]
#[case::hung_past_its_timeout(Failing::Hung, [0, 4, 9, 14])]
#[tokio::test(start_paused = true)]
async fn a_failing_handler_is_tried_again_after_a_doubling_wait_until_its_attempts_are_spent(#[case] failing: Failing, #[case] starts: [u64; 4]) -> Result<(), Failed> {
    let (queue, opened, seen) = (MemoryQueue::new(PositiveDuration::week()), Instant::now(), RefCell::new(Vec::new()));
    let id = queue.send(NewJob::new(&1)?);
    let worker = queue.worker(WorkerConfig { timeout: Some(seconds(3)), ..config() });
    let buried = async {
        while queue.dead_letters().is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
    };
    let run = worker.run(ONE, buried, async |delivery| {
        seen.borrow_mut().push((delivery.envelope().lease.attempt.get(), opened.elapsed().as_secs()));
        match failing {
            Failing::Returned => Outcome::Retry { delay: None },
            Failing::Panicked => resume_unwind(Box::new("the handler failed")),
            Failing::Hung => pending().await,
        }
    });
    run.await?;
    assert_eq!(seen.into_inner(), (1..).zip(starts).collect::<Vec<_>>(), "the start of each attempt");
    assert_eq!(queue.dead_letters().iter().map(|letter| (letter.id.as_str(), letter.cause)).collect::<Vec<_>>(), [(id.as_str(), DeadLetterCause::Attempts)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn slots_run_side_by_side_and_never_more_than_stated() -> Result<(), Failed> {
    let (queue, opened, stop) = (MemoryQueue::new(PositiveDuration::week()), Instant::now(), Notify::new());
    let (running, most, left) = (Cell::new(0), Cell::new(0), Cell::new(10));
    for number in 0..left.get() {
        let _id = queue.send(NewJob::new(&number)?);
    }
    let run = queue.worker(config()).run(const { NonZero::new(4).unwrap() }, stop.notified(), async |_| {
        running.update(|count| count + 1);
        most.set(most.get().max(running.get()));
        sleep(Duration::from_secs(1)).await;
        running.update(|count| count - 1);
        left.update(|count| count - 1);
        (left.get() == 0).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((most.get(), opened.elapsed().as_secs()), (4, 3), "ten jobs of a second each through four slots");
    Ok(())
}

// --- [LEASES]

#[tokio::test(start_paused = true)]
async fn a_running_job_stays_with_its_worker_through_many_leases() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let _id = queue.send(NewJob::new(&1)?);
    let (holder, other) = (queue.worker(config()), queue.worker(config()));
    let held = work(&holder).await?;
    assert!(timeout(LEASE * 20, other.poll(1)).await.is_err(), "another worker took a job whose holder is alive");
    holder.complete(held.lease.completion(Outcome::Completed)).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_worker_suspended_past_its_lease_cancels_its_handler_and_hands_the_job_on() -> Result<(), Failed> {
    let (queue, started) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    let _id = queue.send(NewJob::new(&1)?);
    let (reasons, stop) = (RefCell::new(Vec::new()), Notify::new());
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        started.notify_one();
        if delivery.envelope().lease.attempt.get() > 1 {
            stop.notify_one();
            return Outcome::Completed;
        }
        let reason = delivery.cancelled().await;
        reasons.borrow_mut().push(reason);
        Outcome::Completed
    });
    let suspended = async {
        started.notified().await;
        advance(LEASE * 2).await;
    };
    let (ran, ()) = tokio::join!(run, suspended);
    ran?;
    assert_eq!(reasons.into_inner(), [CancellationReason::Lost], "the first attempt learns that it lost its lease");
    Ok(())
}

// --- [CANCELLATION]

#[rstest]
#[case::finishing_after_its_timeout(CancellationReason::Timeout, 1, None)]
#[case::finishing_after_a_shutdown(CancellationReason::Shutdown, 1, None)]
#[case::outstaying_its_timeout(CancellationReason::Timeout, 60, Some(2))]
#[case::outstaying_a_shutdown(CancellationReason::Shutdown, 60, Some(1))]
#[tokio::test(start_paused = true)]
async fn a_handler_that_listens_has_the_grace_period_to_finish(#[case] reason: CancellationReason, #[case] needs: u64, #[case] returned: Option<u32>) -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let _id = queue.send(NewJob::new(&1)?);
    let worker = queue.worker(WorkerConfig { timeout: (reason == CancellationReason::Timeout).then_some(seconds(2)), ..config() });
    let (told, started, ended) = (Cell::new(None), Notify::new(), Notify::new());
    let stop = async { if reason == CancellationReason::Shutdown { started.notified().await } else { ended.notified().await } };
    let run = worker.run(ONE, stop, async |delivery| {
        let _ending = core::mem::DropGuard::new(&ended, Notify::notify_one);
        started.notify_one();
        told.set(told.get().or(Some(delivery.cancelled().await)));
        sleep(Duration::from_secs(needs)).await;
        Outcome::Completed
    });
    let opened = Instant::now();
    run.await?;
    let begins = if reason == CancellationReason::Timeout { Duration::from_secs(2) } else { Duration::ZERO };
    assert_eq!((told.get(), opened.elapsed()), (Some(reason), begins + GRACE.min(Duration::from_secs(needs))), "the reason, and the end of the worker");
    let next = queue.worker(config());
    let left = timeout(Duration::from_secs(5), work(&next)).await.map_or(Ok(None), |handed| handed.map(|envelope| Some(envelope.lease.attempt.get())))?;
    assert_eq!(left, returned, "the attempt another worker makes");
    Ok(())
}

#[rstest]
#[case::settled(Some(1), 1)]
#[case::unsettled(None, 4)]
#[tokio::test(start_paused = true)]
async fn a_stopping_worker_ends_with_its_last_settlement_or_the_grace_of_its_first_request(#[case] settles: Option<u64>, #[case] ends: u64) -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let _id = queue.send(NewJob::new(&1)?);
    let (worker, opened) = (queue.worker(config()), Instant::now());
    let held = work(&worker).await?;
    worker.shutdown();
    let settling = async {
        sleep(Duration::from_secs(settles.unwrap_or(2))).await;
        worker.shutdown();
        if settles.is_some() { worker.complete(held.lease.completion(Outcome::Completed)).await } else { Ok(()) }
    };
    let ending = async {
        while !matches!(worker.poll(1).await?, WorkerEvent::Shutdown) {}
        Ok::<_, JobsError>(opened.elapsed().as_secs())
    };
    let (settled, ended) = tokio::join!(settling, ending);
    settled?;
    assert_eq!(ended?, ends, "seconds until the worker ended");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_poll_dropped_at_any_await_loses_no_job() -> Result<(), Failed> {
    for polls in 0.. {
        let queue = MemoryQueue::new(PositiveDuration::week());
        let mut waiting = vec![queue.send(NewJob::new(&1)?), queue.send(NewJob::new(&2)?)];
        let worker = queue.worker(config());
        let answered = abandoned(polls, worker.poll(1)).await.transpose()?;
        let is_answered = answered.is_some();
        let answered = answered.into_iter().filter_map(|event| if let WorkerEvent::Work(envelope) = event { Some(envelope) } else { None });
        for envelope in answered.map(Ok).chain((usize::from(is_answered)..2).map(|_| Err(()))) {
            let envelope = if let Ok(handed) = envelope { handed } else { work(&worker).await? };
            assert_eq!(envelope.lease.attempt.get(), 1, "a dropped poll spends no attempt, after {polls} polls");
            waiting.retain(|id| *id != envelope.lease.id);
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
async fn a_completion_dropped_at_any_await_settles_its_job_or_leaves_it_in_hand() -> Result<(), Failed> {
    for polls in 0.. {
        let queue = MemoryQueue::new(PositiveDuration::week());
        let _id = queue.send(NewJob::new(&1)?);
        let worker = queue.worker(config());
        let held = work(&worker).await?;
        let done = || worker.complete(held.lease.completion(Outcome::Completed));
        let is_answered = abandoned(polls, done()).await.transpose()?.is_some();
        match done().await {
            Ok(()) => assert!(!is_answered, "an answered completion settled twice"),
            Err(JobsError::LeaseLost { .. }) => {}
            Err(other) => return Err(other.into()),
        }
        assert!(timeout(LEASE * 2, queue.worker(config()).poll(1)).await.is_err(), "the job ran again after {polls} polls");
        if is_answered {
            break;
        }
    }
    Ok(())
}

// --- [WORKFLOWS]

#[tokio::test(start_paused = true)]
async fn a_workflow_performs_each_step_once_through_a_failure_a_sleep_and_a_signal() -> Result<(), Failed> {
    let (queue, stop) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    let _id = queue.send(NewJob::new(&1)?);
    let (effects, paid) = (Cell::new(0), RefCell::new(None));
    let workflow = async |delivery: &Delivery<'_>| -> Result<Option<Outcome>, JobsError> {
        let charge = async || Ok::<_, JobsError>(effects.replace(effects.get() + 1) + 41);
        let receipt = delivery.step("charge", charge).await?;
        if delivery.envelope().lease.attempt.get() == 1 {
            return Ok(Some(Outcome::Retry { delay: None }));
        }
        if !delivery.sleep(seconds(30)).await? {
            let _woken = queue.signal("paid".to_owned(), &"in full")?;
            return Ok(None);
        }
        let Some(SignalResult::Signal(payment)) = delivery.wait("paid", seconds(3_600)).await? else { return Ok(None) };
        paid.replace(Some((receipt, payment.get().to_owned())));
        Ok(Some(Outcome::Completed))
    };
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let outcome = workflow(delivery).await;
        paid.borrow().is_some().then(|| stop.notify_one());
        outcome.map_or(Outcome::Failed, |outcome| outcome.unwrap_or(Outcome::Completed))
    });
    run.await?;
    assert_eq!((effects.get(), paid.into_inner()), (1, Some((41, r#""in full""#.to_owned()))), "one charge, whose receipt outlives every later attempt");
    assert!(queue.dead_letters().is_empty(), "{:?}", queue.dead_letters());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn each_effect_of_each_job_keeps_one_key_through_every_attempt() -> Result<(), Failed> {
    let (queue, stop, keys) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), RefCell::new(Vec::new()));
    let sent = [queue.send(NewJob::new(&1)?), queue.send(NewJob::new(&2)?)];
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        keys.borrow_mut().extend(["charge", "refund"].map(|name| (delivery.envelope().lease.id.clone(), name, delivery.idempotency_key(name))));
        (keys.borrow().len() == 8).then(|| stop.notify_one());
        if delivery.envelope().lease.attempt.get() == 1 { Outcome::Retry { delay: None } } else { Outcome::Completed }
    });
    run.await?;
    let named = keys.into_inner().into_iter().collect::<BTreeSet<_>>();
    let distinct = named.iter().map(|(.., key)| key).collect::<BTreeSet<_>>();
    assert_eq!((named.len(), distinct.len()), (4, 4), "two effects of each of {sent:?}, tried twice: {named:?}");
    Ok(())
}

// --- [TRACES]

#[tokio::test(start_paused = true)]
async fn a_handler_continues_the_trace_of_its_send() -> Result<(), Failed> {
    set_text_map_propagator(TraceContextPropagator::new());
    tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(SdkTracerProvider::builder().build().tracer("jobs"))).init();
    let trace = || Span::current().context().span().span_context().trace_id();
    let (queue, stop, handled) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), Cell::new(TraceId::INVALID));
    let sent = tracing::info_span!("send").in_scope(|| Ok::<_, Failed>((queue.send(NewJob::new(&1)?), trace()).1))?;
    let run = queue.worker(config()).run(ONE, stop.notified(), async |_| {
        handled.set(trace());
        stop.notify_one();
        Outcome::Completed
    });
    run.await?;
    assert_ne!(sent, TraceId::INVALID, "the send ran inside a recorded span");
    assert_eq!(handled.get(), sent, "the trace of the handler");
    Ok(())
}
