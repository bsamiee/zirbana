use core::cell::{Cell, RefCell};
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::panic::resume_unwind;

use futures::future::OptionFuture;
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
use zirbana_jobs::{CancellationReason, DeadLetterCause, Delivery, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, RetryPolicy, SignalResult, StepError, WorkerConfig, WorkerEvent};
use zirbana_jobs_tests::versions::an_older_version_finishes_its_runs_and_takes_no_new_job;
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
#[case::returned(Failing::Returned, [0, 1, 3, 5], "card declined")]
#[case::panicked(Failing::Panicked, [0, 1, 3, 5], "panicked: the handler failed")]
#[case::hung_past_its_timeout(Failing::Hung, [0, 4, 9, 14], "ran longer than 3s")]
#[tokio::test(start_paused = true)]
async fn a_failing_handler_is_tried_again_after_a_doubling_wait_until_its_attempts_are_spent(#[case] failing: Failing, #[case] starts: [u64; 4], #[case] reason: &str) -> Result<(), Failed> {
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
            Failing::Returned => Outcome::Retry { delay: None, reason: Some("card declined".to_owned()) },
            Failing::Panicked => resume_unwind(Box::new("the handler failed")),
            Failing::Hung => pending().await,
        }
    });
    run.await?;
    assert_eq!(seen.into_inner(), (1..).zip(starts).collect::<Vec<_>>(), "the start of each attempt");
    assert_eq!(queue.dead_letters().iter().map(|letter| (letter.id, letter.cause, letter.failure.as_deref())).collect::<Vec<_>>(), [(id, DeadLetterCause::Attempts, Some(reason))]);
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
async fn a_worker_suspended_past_its_lease_keeps_the_job_that_nobody_took() -> Result<(), Failed> {
    let (queue, started) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    let _id = queue.send(NewJob::new(&1)?);
    let (attempts, stop) = (RefCell::new(Vec::new()), Notify::new());
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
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
    assert_eq!((attempts.into_inner(), queue.dead_letters().len()), (vec![1], 0), "the store alone says that a lease is lost");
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
    let (effects, keys, paid) = (Cell::new(0), RefCell::new(Vec::new()), RefCell::new(None));
    let workflow = async |delivery: &Delivery<'_>| -> Result<Option<Outcome>, JobsError> {
        keys.borrow_mut().push(delivery.idempotency_key("charge"));
        let charge = async || Ok::<_, JobsError>(effects.replace(effects.get() + 1) + 41);
        let receipt = delivery.step("charge", charge).await?;
        if delivery.envelope().lease.attempt.get() == 1 {
            return Ok(Some(Outcome::Retry { delay: None, reason: None }));
        }
        if !delivery.sleep(Duration::from_secs(30)).await? {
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
        outcome.map_or_else(|error| Outcome::Failed { reason: Some(error.to_string()) }, |outcome| outcome.unwrap_or(Outcome::Completed))
    });
    run.await?;
    let keys = keys.into_inner();
    assert_eq!((effects.get(), paid.into_inner()), (1, Some((41, r#""in full""#.to_owned()))), "one charge, whose receipt outlives every later attempt");
    assert!(keys.len() == 3 && keys.iter().all(|key| Some(key) == keys.first()), "each attempt names its outside effect alike: {keys:?}");
    assert!(queue.dead_letters().is_empty(), "{:?}", queue.dead_letters());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn steps_side_by_side_and_inside_another_each_read_their_own_result_back() -> Result<(), Failed> {
    let (queue, stop) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    let _id = queue.send(NewJob::new(&1)?);
    let (effects, read) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let workflow = async |delivery: &Delivery<'_>| -> Result<(), JobsError> {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |to: u64, fails: bool| {
            let effect = async || {
                sleep(Duration::from_secs(3 - to)).await;
                effects.borrow_mut().push((attempt, format!("mail {to}")));
                if fails { Err(JobsError::UnsupportedOperation { operation: "reach the mail server" }) } else { Ok(to) }
            };
            delivery.step("mail", effect).await
        };
        let pack = delivery.step("pack", async || {
            let label = delivery.step("label", async || Ok::<_, JobsError>(7)).await?;
            effects.borrow_mut().push((attempt, format!("pack {label}")));
            Ok::<_, JobsError>(label + 1)
        });
        let (first, second, packed) = tokio::join!(mail(1, attempt == 1), mail(2, false), pack);
        read.borrow_mut().push((attempt, second?, packed?));
        let last = (attempt, first?, mail(3, false).await?);
        read.borrow_mut().push(last);
        Ok(())
    };
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let outcome = workflow(delivery).await;
        outcome.is_ok().then(|| stop.notify_one());
        outcome
    });
    run.await?;
    let performed = [(1, "pack 7"), (1, "mail 2"), (1, "mail 1"), (2, "mail 1"), (2, "mail 3")].map(|(attempt, effect)| (attempt, effect.to_owned()));
    assert_eq!((effects.into_inner(), read.into_inner()), (performed.to_vec(), vec![(1, 2, 8), (2, 2, 8), (2, 1, 3)]), "each effect once, but the failed one, and what its call read");
    assert!(queue.dead_letters().is_empty(), "{:?}", queue.dead_letters());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failed_step_refuses_the_later_calls_of_its_attempt_and_the_next_attempt_runs_them_all() -> Result<(), Failed> {
    let (queue, stop, seen) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), RefCell::new(Vec::new()));
    let _id = queue.send(NewJob::new(&1)?);
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let mail = async |to: u32| {
            let effect = async || if (attempt, to) == (1, 1) { Err(JobsError::UnsupportedOperation { operation: "reach the mail server" }) } else { Ok(to) };
            delivery.step("mail", effect).await
        };
        let first = mail(1).await;
        let paused = OptionFuture::from(first.is_err().then(|| delivery.sleep(Duration::from_secs(1)))).await;
        let second = mail(2).await;
        let is_refused = [paused.is_some_and(|paused| matches!(paused, Err(JobsError::UnfinishedStep { .. }))), matches!(second, Err(StepError::Worker(JobsError::UnfinishedStep { .. })))];
        seen.borrow_mut().push((attempt, first.ok(), second.ok(), is_refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    let attempts = vec![(1, None, None, [true, true]), (2, Some(1), Some(2), [false, false])];
    assert_eq!((seen.into_inner(), queue.dead_letters().len()), (attempts, 0), "what each attempt read of both mails, and whether its sleep and its second mail were refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_sleep_waits_for_the_step_beside_it_and_is_refused_in_the_effect_of_one() -> Result<(), Failed> {
    let (queue, stop, seen, effects) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    let _id = queue.send(NewJob::new(&1)?);
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let charging = delivery.step("charge", async || {
            let paused = delivery.sleep(Duration::from_secs(1)).await;
            sleep(Duration::from_secs(3)).await;
            effects.borrow_mut().push(paused.is_err_and(|refusal| matches!(refusal, JobsError::PauseInStep { step, .. } if step == "charge")));
            Ok::<_, JobsError>(41)
        });
        let (charged, woke) = tokio::join!(charging, delivery.sleep(Duration::from_secs(30)));
        let woke = woke.ok();
        seen.borrow_mut().push((charged.ok(), woke));
        (woke == Some(true)).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!(seen.into_inner(), [(Some(41), Some(false)), (Some(41), Some(true))], "the charge and the sleep of each run");
    assert_eq!((effects.into_inner(), queue.dead_letters().len()), (vec![true], 0), "one whole effect, whose own sleep was refused");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_outer_step_fails_with_an_inner_one_its_effect_passed_over() -> Result<(), Failed> {
    let (queue, stop, seen) = (MemoryQueue::new(PositiveDuration::week()), Notify::new(), RefCell::new(Vec::new()));
    let _id = queue.send(NewJob::new(&1)?);
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let attempt = delivery.envelope().lease.attempt.get();
        let packed = delivery.step("pack", async || {
            let label = async || if attempt == 1 { Err(JobsError::UnsupportedOperation { operation: "print" }) } else { Ok(7) };
            drop(delivery.step("label", label).await);
            Ok::<_, JobsError>(8)
        });
        let packed = packed.await;
        let refused = packed.as_ref().is_err_and(|failure| matches!(failure, StepError::Worker(JobsError::UnfinishedStep { step, .. }) if step == "label"));
        seen.borrow_mut().push((packed.ok(), refused));
        (attempt > 1).then(|| stop.notify_one());
        Outcome::Completed
    });
    run.await?;
    assert_eq!((seen.into_inner(), queue.dead_letters().len()), (vec![(None, true), (Some(8), false)], 0), "the outer step of each attempt");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_step_that_ran_beside_another_and_is_gone_diverges_its_job() -> Result<(), Failed> {
    let (queue, stop) = (MemoryQueue::new(PositiveDuration::week()), Notify::new());
    let id = queue.send(NewJob::new(&1)?);
    let run = queue.worker(config()).run(ONE, stop.notified(), async |delivery| {
        let record = async |name: &str| delivery.step(name, async || Ok::<_, JobsError>(1)).await.map(drop);
        if delivery.envelope().lease.attempt.get() == 1 {
            let _recorded = tokio::join!(record("charge"), record("mail"));
            return Outcome::Retry { delay: None, reason: None };
        }
        let _charged = record("charge").await;
        stop.notify_one();
        Outcome::Completed
    });
    run.await?;
    assert_eq!(queue.dead_letters().iter().map(|letter| (letter.id, letter.cause)).collect::<Vec<_>>(), [(id, DeadLetterCause::Diverged)]);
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

#[tokio::test(start_paused = true)]
async fn an_older_version_in_memory_finishes_its_runs_and_takes_no_new_job() -> Result<(), Failed> {
    an_older_version_finishes_its_runs_and_takes_no_new_job(&MemoryQueue::new(PositiveDuration::week())).await
}
