use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;

use opentelemetry::global::set_text_map_propagator;
use opentelemetry::trace::{TraceContextExt, TraceId, TracerProvider};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use serde_json::error::Category;
use tokio::sync::Notify;
use tokio::time::{self, Instant};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use zirbana_jobs::dead_letters::DeadLetterCause;
use zirbana_jobs::{CancellationReason, HandlerRequest, HandlerResponse, JobsError, Lease, MemoryQueue, NewJob, Outcome, PositiveDuration, Shutdown, SignalResult, WorkerConfig};
use zirbana_jobs_tests::{Failed, completed, work};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WORKFLOWS]

#[tokio::test(start_paused = true)]
async fn a_single_runner_slot_retries_a_timeout_and_reports_a_decoding_failure_to_the_handler() -> Result<(), Failed> {
    #[derive(serde::Deserialize)]
    struct Task {
        quantity: u32,
    }

    let queue = MemoryQueue::new(PositiveDuration::week());
    let timeout = Duration::from_secs(2);
    let worker = queue.worker(WorkerConfig { timeout: PositiveDuration::new(timeout), ..WorkerConfig::default() });
    let start = Instant::now();
    let slow = queue.send(NewJob::new(&serde_json::json!({"quantity": 73}))?);
    let malformed = queue.send(NewJob::new(&serde_json::json!({"quantity": "not a number"}))?);
    let stop = Notify::new();
    let seen = RefCell::new(Vec::new());
    let run = worker.run::<Task>(NonZero::<u16>::MIN, Shutdown::default(), stop.notified(), async |delivery| {
        let envelope = delivery.envelope();
        let payload = envelope.payload.as_ref().map(|task| task.quantity).map_err(|error| (error.inner().classify(), error.path().to_string()));
        let attempt = envelope.lease.attempt.get();
        seen.borrow_mut().push((envelope.lease.clone(), payload.clone(), start.elapsed()));
        match (&payload, attempt) {
            (Ok(73), 1) => pending::<Outcome>().await,
            (Err((Category::Data, _)), _) => Outcome::Failed,
            _ => {
                stop.notify_one();
                Outcome::Completed
            }
        }
    });
    let bound = Duration::from_secs(10);
    time::timeout(bound, run).await.map_err(|source| Failed::Deadline { operation: "finish the retried handler", bound, source })??;
    let seen = seen.into_inner();
    let deliveries = seen.iter().map(|(lease, payload, at)| (lease.id.as_str(), lease.attempt.get(), payload, *at)).collect::<Vec<_>>();
    assert_eq!(
        deliveries,
        [(slow.as_str(), 1, &Ok(73), Duration::ZERO), (malformed.as_str(), 1, &Err((Category::Data, "quantity".to_owned())), timeout), (slow.as_str(), 2, &Ok(73), timeout + Duration::from_secs(1))],
        "one slot admits later work only after timeout, and the original job returns after backoff",
    );
    assert_matches!(seen.as_slice(), [(first, _, _), (_, _, _), (retry, _, _)] if first.delivery != retry.delivery, "timeout retry replaces the delivery identity");
    assert_matches!(
        queue.dead_letters(NonZero::<u16>::MAX).as_slice(),
        [letter] if letter.id == malformed && letter.cause == DeadLetterCause::Failed && letter.payload.get() == r#"{"quantity":"not a number"}"#,
        "the malformed payload reaches the handler and only its job ends in the dead queue",
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn typed_steps_recover_one_effect_through_sleep_and_wait() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let start = Instant::now();
    let id = queue.send(NewJob::new(&73_u32)?);
    let stop = Notify::new();
    let suspended = Notify::new();
    let effects = Cell::new(0_u8);
    let seen = RefCell::new(Vec::new());
    let final_result = RefCell::new(None);
    let run = worker.run::<u32>(NonZero::<u16>::MIN, Shutdown::default(), stop.notified(), async |delivery| {
        let envelope = delivery.envelope();
        let name = "reserve";
        let key = delivery.idempotency_key(name);
        let other_key = delivery.idempotency_key("publish");
        seen.borrow_mut().push((envelope.lease.clone(), start.elapsed(), key, other_key));
        let result: Result<_, JobsError> = async {
            let receipt = delivery
                .step(name, async || {
                    effects.update(|count| count + 1);
                    Ok::<_, JobsError>("R3".to_owned())
                })
                .await?;
            let sleep = const { PositiveDuration::new(Duration::from_secs(2)).unwrap() };
            if !delivery.sleep(sleep).await? {
                return Ok(None);
            }
            let timeout = const { PositiveDuration::new(Duration::from_hours(1)).unwrap() };
            match delivery.wait("approved:73", timeout).await? {
                None => {
                    suspended.notify_one();
                    Ok(None)
                }
                Some(waited) => Ok(Some((receipt, waited))),
            }
        }
        .await;
        match result {
            Ok(None) => Outcome::Completed,
            resolved => {
                let outcome = resolved.as_ref().map_or(Outcome::Failed, |_| Outcome::Completed);
                final_result.replace(Some(resolved));
                stop.notify_one();
                outcome
            }
        }
    });
    let emit = async {
        suspended.notified().await;
        queue.signal("approved:73".to_owned(), &"ana")
    };
    let bound = Duration::from_secs(10);
    let (ran, woken) = time::timeout(bound, async { tokio::join!(run, emit) }).await.map_err(|source| Failed::Deadline { operation: "finish a suspended workflow", bound, source })?;
    ran?;
    assert_eq!(woken?, 1, "the event wakes the typed workflow");
    assert_eq!(effects.get(), 1, "each replay reads the same durable effect");
    assert_matches!(
        final_result.into_inner().transpose()?,
        Some(Some((receipt, SignalResult::Signal(payload)))) if receipt == "R3" && payload.get() == r#""ana""#,
        "the final invocation receives the original receipt and the event",
    );
    assert_matches!(
        seen.into_inner().as_slice(),
        [(first, initial, key, other), (second, resumed, reused, _), (third, approved, final_key, _)]
            if first.id == id && first.id == second.id && second.id == third.id
                && first.attempt == NonZero::<u32>::MIN && first.attempt == second.attempt && second.attempt == third.attempt
                && first.delivery != second.delivery && second.delivery != third.delivery && first.delivery != third.delivery
                && [*initial, *resumed, *approved] == [Duration::ZERO, Duration::from_secs(2), Duration::from_secs(2)]
                && key == reused && reused == final_key && key != other,
        "sleep and wait keep the attempt and idempotency key across distinct leases",
    );
    assert_matches!(queue.dead_letters(NonZero::<u16>::MIN).as_slice(), [], "suspending a typed delivery does not settle it");
    Ok(())
}

// --- [TRACES]

#[tokio::test(start_paused = true)]
async fn a_handler_continues_the_trace_of_its_send() -> Result<(), Failed> {
    set_text_map_propagator(TraceContextPropagator::new());
    let provider = SdkTracerProvider::builder().build();
    let _subscriber = tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(provider.tracer("jobs"))).set_default();
    let trace = || Span::current().context().span().span_context().trace_id();
    let queue = MemoryQueue::new(PositiveDuration::week());
    let sent = tracing::info_span!("send").in_scope(|| {
        let _id = queue.send(NewJob::new(&73_u32)?);
        Ok::<_, Failed>(trace())
    })?;
    let stop = Notify::new();
    let handled = Cell::new(TraceId::INVALID);
    let run = queue.worker(WorkerConfig::default()).run::<u32>(NonZero::<u16>::MIN, Shutdown::default(), stop.notified(), async |_| {
        handled.set(trace());
        stop.notify_one();
        Outcome::Completed
    });
    run.await?;
    assert_ne!(sent, TraceId::INVALID, "the send ran inside a recorded span");
    assert_eq!(handled.get(), sent, "the handler's span belongs to the trace of its send");
    Ok(())
}

// --- [SHUTDOWN]

#[tokio::test(start_paused = true)]
async fn shutdown_signals_cooperative_handlers_before_releasing_an_unresponsive_delivery() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let start = Instant::now();
    let cooperative = queue.send(NewJob::new(&73_u32)?);
    let blocked = queue.send(NewJob::new(&74_u32)?);
    let running = Notify::new();
    let stop = Notify::new();
    let signalled = Cell::new(None);
    let finished = Cell::new(None);
    let former = RefCell::<Option<Lease>>::new(None);
    let grace = const { PositiveDuration::new(Duration::from_secs(4)).unwrap() };
    let run = worker.run::<u32>(const { NonZero::new(2).unwrap() }, Shutdown { grace_period: grace }, stop.notified(), async |delivery| match &delivery.envelope().payload {
        Ok(73) => {
            signalled.set(Some((delivery.cancelled().await, start.elapsed())));
            time::sleep(Duration::from_secs(1)).await;
            finished.set(Some(start.elapsed()));
            Outcome::Completed
        }
        Ok(74) => {
            former.replace(Some(delivery.envelope().lease.clone()));
            running.notify_one();
            pending::<Outcome>().await
        }
        _ => Outcome::Failed,
    });
    let request_shutdown = async {
        running.notified().await;
        stop.notify_one();
    };
    let bound = Duration::from_secs(10);
    let (ran, ()) = time::timeout(bound, async { tokio::join!(run, request_shutdown) }).await.map_err(|source| Failed::Deadline { operation: "drain two handlers", bound, source })?;
    ran?;
    assert_eq!(signalled.get(), Some((CancellationReason::Shutdown, Duration::ZERO)), "cooperative handlers learn of shutdown when grace starts");
    assert_eq!(finished.get(), Some(Duration::from_secs(1)), "a cooperative handler can finish during grace");
    assert_eq!(start.elapsed(), grace.get(), "an unresponsive handler holds the runner until grace expires");

    let replacement = queue.worker(WorkerConfig::default());
    let resumed = work(&replacement).await?;
    assert_matches!(
        former.into_inner(),
        Some(lease) if lease.id == blocked && resumed.lease.id == blocked && lease.delivery != resumed.lease.delivery && resumed.lease.attempt.get() == 2,
        "the unresponsive handler's job is available again with a fresh lease, after job {cooperative} settled",
    );
    assert_eq!(resumed.decode::<u32>()?, 74, "only the unresponsive job returns");
    completed(&replacement, &resumed, Outcome::Completed).await?;
    Ok(())
}

// --- [IDENTITY]

#[tokio::test(start_paused = true)]
async fn a_foreign_consumer_and_the_worker_agree_on_the_existing_idempotency_key() -> Result<(), Failed> {
    let queue = MemoryQueue::new(PositiveDuration::week());
    let worker = queue.worker(WorkerConfig::default());
    let key = worker.handle(HandlerRequest::Key { id: "1".to_owned(), name: "post".to_owned() }).await?;
    assert_matches!(key, HandlerResponse::Key(text) if text == "054f0f7a-ddbd-c885-6ad0-180970057f4e", "the existing wire fixture for job 1 and step post");
    Ok(())
}
