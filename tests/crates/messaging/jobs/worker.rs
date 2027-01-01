use core::cell::{Cell, RefCell};
use core::error::Error;
use core::net::Ipv4Addr;
use core::{assert_matches, future::pending, iter, mem::DropGuard, num::NonZero, pin::pin, time::Duration};
use std::panic::resume_unwind;

use futures::future::{FutureExt, join};
use opentelemetry::global::set_text_map_propagator;
use opentelemetry::trace::{TraceContextExt, TraceId, TracerProvider};
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracerProvider};
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_oneof};
use proptest::{option, property_test, test_runner::TestCaseError};
use rstest::rstest;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::yield_now;
use tokio::time::{Instant, advance, pause, sleep, sleep_until, timeout};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
use zirbana_faults::{block_on_paused, cancel_after};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{CancellationReason, DeadLetterCause, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, PositiveDuration, Postgres, RetryPolicy, WorkerConfig};
use zirbana_jobs_tests::work;

use crate::delivery::ended;
use crate::{GRACE, LEASE, ONE_SLOT, queued_job, seconds, settle, worker_config};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum HandlerFailure {
    Retry,
    Panic,
    Timeout,
}

#[derive(Debug, Clone)]
struct Attempt {
    deadline: Option<Duration>,
    timeout: Option<Duration>,
    stops: Vec<Duration>,
    cancelled: Option<Duration>,
    acts: Duration,
    returns: Duration,
    sleeps: bool,
    observes: bool,
    yields: usize,
}

impl Attempt {
    const UNEVEN_LEASE: PositiveDuration = PositiveDuration::new(Duration::from_millis(10_200)).unwrap();

    fn drawn() -> impl Strategy<Value = Self> {
        let second = || (0_u64..9).prop_map(Duration::from_secs);
        let limit = || option::of((1_u64..9).prop_map(Duration::from_secs));
        let handler = (second(), prop_oneof![Just(Duration::ZERO), second()], any::<bool>(), any::<bool>(), 0_usize..3);
        (limit(), limit(), vec(second(), 0..3), option::of(second()), handler).prop_map(|(deadline, timeout, stops, cancelled, (acts, stays, sleeps, observes, yields))| {
            let cancelled = cancelled.map(|second| second + Duration::from_millis(500)).filter(|at| *at < acts);
            Self { deadline, timeout, stops, cancelled, acts, returns: acts + stays, sleeps, observes, yields }
        })
    }

    async fn run(&self) -> Result<Ending, TestCaseError> {
        const MOMENT: PositiveDuration = PositiveDuration::new(Duration::from_millis(1)).unwrap();
        let (queue, opened, told) = (MemoryQueue::new(PositiveDuration::week()), Instant::now(), Cell::new(None));
        let retry = RetryPolicy { initial: MOMENT, ..RetryPolicy::default() };
        let config = WorkerConfig { lease: Self::UNEVEN_LEASE, timeout: self.timeout.and_then(PositiveDuration::new), retry, ..worker_config() };
        let id = queue.send(self.deadline.and_then(PositiveDuration::new).into_iter().fold(NewJob::new(&1)?, NewJob::with_deadline));
        let worker = queue.worker(config.clone());
        let reach = async |moment: Duration| {
            sleep_until(opened + moment).await;
            for _ in 0..self.yields {
                yield_now().await;
            }
        };
        let handling = work(&worker).await?.handle(async |delivery| {
            let cancellation = self.observes.then(|| delivery.cancellation());
            let listening = async {
                if let Some(cancellation) = &cancellation {
                    cancellation.cancelled().await;
                    told.set(Some(opened.elapsed()));
                }
                pending().await
            };
            let working = async {
                reach(self.acts).await;
                if self.sleeps {
                    drop(delivery.sleep(MOMENT.get()).await);
                } else if self.returns > self.acts {
                    drop(delivery.complete(Outcome::Completed).await);
                }
                reach(self.returns).await;
            };
            tokio::select! { () = working => (), () = listening => () }
        });
        let stopping = async {
            for wait in &self.stops {
                sleep(*wait).await;
                worker.shutdown();
            }
        };
        let cancelling = async {
            if let Some(moment) = self.cancelled {
                sleep_until(opened + moment).await;
                _ = queue.cancel(id);
            }
        };
        let answer = tokio::select! {
            biased;
            answer = handling => answer,
            answer = async { join(stopping, cancelling).then(|_| pending()).await } => answer,
        };
        let refusal = match answer {
            Ok(()) => None,
            Err(JobsError::Revoked { reason, .. }) => Some(reason),
            Err(failure) => return Err(failure.into()),
        };
        worker.shutdown();
        prop_assert!(worker.poll(1).await?.is_none(), "a worker that ends handed the job over");
        let (at, job) = (opened.elapsed(), ended(queue.status(id).as_ref()));
        let next = if job.is_none() { Some(work(&queue.worker(config)).await?.envelope().lease.attempt.get()) } else { None };
        Ok(Ending { at, told: told.get().filter(|told| *told < at), refusal, job, next })
    }

    fn ending(&self, is_handler_first: bool) -> Ending {
        let renewal = Self::UNEVEN_LEASE.get() / 2;
        let deadline = self.deadline.map(|at| (at, CancellationReason::Expired));
        let limit = iter::chain(deadline, self.timeout.map(|at| (at, CancellationReason::Timeout))).min_by_key(|(at, _)| *at);
        let stopped = self.stops.first().map(|&at| (at, CancellationReason::Shutdown));
        let lost = self.cancelled.map(|at| (renewal * (1 + u32::from(at > renewal)), CancellationReason::Lost));
        let grace = |&(at, reason): &(Duration, CancellationReason)| (self.observes || reason == CancellationReason::Shutdown).then_some(at + GRACE);
        let over = |told: &[(Duration, CancellationReason)]| told.iter().map(|told| grace(told).unwrap_or(told.0)).min().unwrap_or(Duration::MAX);
        let mut told = iter::chain(limit, stopped).chain(lost).collect::<Vec<_>>();
        let has_acted = self.acts < over(&told) || is_handler_first && self.acts == over(&told);
        let refused = lost.map(|(_, reason)| reason).or(self.sleeps.then_some(CancellationReason::Suspended)).filter(|_| has_acted);
        let is_answered = !self.sleeps || told.iter().filter_map(grace).all(|end| end != self.acts);
        told.extend(refused.filter(|_| is_answered).map(|reason| (self.acts, reason)));
        let at = self.returns.min(over(&told));
        let strongest = told.iter().filter(|(told, _)| *told <= at).map(|(_, reason)| *reason).max();
        let is_completed = has_acted && refused.is_none();
        let is_lost = self.cancelled.is_some_and(|cancelled| cancelled < at);
        let is_taken_back = has_acted || self.observes || stopped.is_some_and(|(stopped, _)| stopped + GRACE <= at);
        let refusal = if is_taken_back { strongest } else { is_lost.then_some(CancellationReason::Lost) };
        let failure = if is_lost { Some(DeadLetterCause::Cancelled) } else { self.deadline.filter(|deadline| *deadline <= at).map(|_| DeadLetterCause::Expired) };
        let job = if is_completed { Some(Ok(())) } else { failure.map(Err) };
        let is_free = has_acted || strongest == Some(CancellationReason::Shutdown);
        Ending {
            at,
            told: told.iter().map(|(told, _)| *told).min().filter(|told| self.observes && *told < at),
            refusal: refusal.filter(|_| !is_completed),
            job,
            next: job.is_none().then_some(if is_free { 1 } else { 2 }),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Ending {
    at: Duration,
    told: Option<Duration>,
    refusal: Option<CancellationReason>,
    job: Option<Result<(), DeadLetterCause>>,
    next: Option<u32>,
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

#[property_test(config = ProptestConfig::with_cases(4_096))]
fn an_attempt_ends_with_its_handler_or_by_the_strongest_of_its_limits(#[strategy = Attempt::drawn()] attempt: Attempt) {
    let (ending, right) = (block_on_paused(attempt.run())??, [true, false].map(|is_handler_first| attempt.ending(is_handler_first)));
    prop_assert!(right.contains(&ending), "{ending:?} where only {right:?} are right");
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
