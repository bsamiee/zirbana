use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::time::Duration;
use core::{any::Any, mem, num::NonZero, panic::AssertUnwindSafe, pin::pin};
use std::sync::{Arc, Weak, nonpoison::Mutex};
use std::{collections::BTreeMap, error::Report};

use futures::future::{BoxFuture, FutureExt, Shared, TryFutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::fmt::friendly::SpanPrinter;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::{self, oneshot, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use self::state_machine::{Input, WorkerState};
use crate::errors::JobsError;
use crate::job::{Cancellation, CancellationReason, Completion, Envelope, Outcome};
use crate::schedule::{PositiveDuration, Schedule};
use crate::workflow::{Answer, Call, Delivery, Question, Settlement};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod driver;
pub(crate) mod state_machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Worker {
    id: Uuid,
    draining: watch::Receiver<Option<Draining>>,
    inputs: UnboundedSender<Input>,
    request_sequence: AtomicU32,
    slots: watch::Sender<Option<u16>>,
    state: Weak<Mutex<WorkerState>>,
    readiness: sync::Mutex<Receiver<()>>,
    pub(crate) stopping: CancellationToken,
    config: Arc<WorkerConfig>,
    stopped: Shared<BoxFuture<'static, Result<(), JobsError>>>,
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<crate::Postgres>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draining {
    pub handling: Vec<Uuid>,
    pub settling: Vec<Uuid>,
    pub leasing: bool,
    pub cancellations: usize,
    pub handling_until: time::Instant,
    pub shutdown_until: time::Instant,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub timeout: Option<PositiveDuration>,
    pub retry: RetryPolicy,
    pub version: Option<String>,
    pub schedules: Vec<Schedule>,
    pub lease: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(30)).unwrap() },
    pub poll_interval: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub grace_period: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(8)).unwrap() },
}

impl WorkerConfig {
    fn timeout_reason(&self) -> Option<String> { self.timeout.map(|limit| format!("ran longer than {}", SpanPrinter::new().unsigned_duration_to_string(&limit.get()))) }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    pub cap: PositiveDuration = const { PositiveDuration::new(Duration::from_mins(5)).unwrap() },
    pub initial: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub jitter: bool,
}

impl RetryPolicy {
    pub(crate) fn backoff(&self, job: Uuid, attempt: NonZero<u32>) -> Duration {
        let doubled = self.initial.get().as_micros().saturating_mul(2_u128.saturating_pow(attempt.get() - 1));
        let stated = doubled.min(self.cap.get().as_micros());
        let share = if self.jitter { job.as_u128() % (1 << u32::BITS) } else { 0 };
        let earlier = (stated / 2 * share) >> u32::BITS;
        Duration::from_micros(u64::try_from(stated - earlier).unwrap_or(u64::MAX))
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum WorkerEvent {
    Work(Envelope),
    Cancel(Cancellation),
    Shutdown,
}

impl Worker {
    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

    #[must_use]
    pub fn draining(&self) -> watch::Receiver<Option<Draining>> { self.draining.clone() }

    pub async fn poll(&self, slots: u16) -> Result<WorkerEvent, JobsError> {
        let mut readiness = self.readiness.lock().await;
        let asking = mem::DropGuard::new(&self.slots, |asked| _ = asked.send_replace(None));
        self.slots.send_replace(Some(slots));
        while readiness.recv().await.is_some() {
            let Some(shared) = self.state.upgrade() else { break };
            let mut state = shared.lock();
            let available = NonZero::new(slots).filter(|_| !self.stopping.is_cancelled());
            let Some(event) = state.next_event(time::Instant::now(), available) else { continue };
            drop(asking);
            return event;
        }
        self.stopped.clone().await.map(|()| WorkerEvent::Shutdown)
    }

    pub async fn complete(&self, Completion { id, delivery, outcome }: Completion) -> Result<(), JobsError> { self.call((id, delivery), Question::Complete(outcome)).await.map(drop) }

    pub(crate) fn next_request_id(&self) -> u32 { self.request_sequence.fetch_add(1, Ordering::Relaxed) }

    pub(crate) fn tell(&self, (id, delivery): (Uuid, Uuid), call: Call) { drop(self.inputs.send(Input::Called { id, delivery, call })); }

    pub(crate) fn call(&self, (id, delivery): (Uuid, Uuid), question: Question) -> impl Future<Output = Result<Answer, JobsError>> {
        let (reply, answer) = oneshot::channel();
        self.tell((id, delivery), Call::Query(question, reply));
        async move {
            match answer.await {
                Ok(answered) => answered,
                Err(_dropped) if self.inputs.is_closed() => self.stopped.clone().await.and(Err(JobsError::WorkerStopped { source: None })),
                Err(_dropped) => Err(JobsError::LeaseLost { id, delivery }),
            }
        }
    }

    pub fn shutdown(&self) { self.stopping.cancel(); }

    pub async fn close(self) -> Result<(), JobsError> {
        self.shutdown();
        let stopped = self.stopped.clone();
        drop(self);
        stopped.await
    }

    pub async fn run<R: Into<Outcome>>(self, slots: NonZero<u16>, stop: impl Future<Output = ()>, process: impl AsyncFn(&Delivery<'_>) -> R) -> Result<(), JobsError> {
        let mut stop = pin!(stop.fuse());
        let (mut handling, mut settling) = (FuturesUnordered::new(), FuturesUnordered::new());
        let mut cancellations = BTreeMap::<Uuid, watch::Sender<Option<CancellationReason>>>::new();
        let mut ended = Ok(());
        loop {
            let free = slots.get().saturating_sub(u16::try_from(handling.len()).unwrap_or(u16::MAX));
            tokio::select! {
                biased;
                () = &mut stop => self.shutdown(),
                Some(handled) = handling.next() => {
                    let (delivery, completion): (_, Option<Completion>) = handled;
                    cancellations.remove(&delivery);
                    settling.extend(completion.map(|completion| self.settle(completion)));
                }
                Some(()) = settling.next() => {}
                polled = self.poll(free) => match polled {
                    Ok(WorkerEvent::Work(envelope)) => {
                        let (delivery, (cancel, cancelled)) = (envelope.lease.delivery, watch::channel(None));
                        cancellations.insert(delivery, cancel);
                        handling.push(self.handle(envelope, cancelled, &process).map(move |completion| (delivery, completion)));
                    }
                    Ok(WorkerEvent::Cancel(Cancellation { lease, reason })) => cancellations.get(&lease.delivery).into_iter().for_each(|cancel| _ = cancel.send_replace(Some(reason))),
                    Ok(WorkerEvent::Shutdown) => break,
                    Err(error) => {
                        ended = ended.and(Err(error));
                        if self.inputs.is_closed() {
                            break;
                        }
                        self.shutdown();
                    }
                },
            }
        }
        drop(cancellations);
        settling.collect::<()>().await;
        handling.map(drop).collect::<()>().await;
        ended
    }

    async fn handle<R: Into<Outcome>>(&self, envelope: Envelope, cancelled: watch::Receiver<Option<CancellationReason>>, process: &impl AsyncFn(&Delivery<'_>) -> R) -> Option<Completion> {
        let delivery = Delivery { worker: self, envelope, cancelled, settlement: Mutex::default(), cooperative: AtomicBool::default() };
        let lease = delivery.envelope.lease;
        let span = tracing::info_span!(
            "process work",
            otel.kind = "consumer",
            messaging.operation.name = "process",
            messaging.message.id = %lease.id,
            messaging.delivery.attempt = lease.attempt.get(),
            delivery = %lease.delivery,
            position = delivery.envelope.position,
        );
        delivery.envelope.continue_trace(&span).unwrap_or_else(|error| tracing::trace!(error = %Report::new(&error), "Could not attach the sender's trace to the handler span"));
        let handling = AssertUnwindSafe(async { Into::<Outcome>::into(process(&delivery).await) }).catch_unwind().map_err(|payload| panic_message(&*payload)).instrument(span);
        let expiring = async {
            let reason = delivery.cancellation_reason().await;
            let until = match reason {
                _ if !delivery.cooperative.load(Ordering::Relaxed) => None,
                CancellationReason::Timeout => self.state.upgrade().and_then(|state| state.lock().cancellation_deadline(lease.delivery)),
                CancellationReason::Lost => Some(time::Instant::now() + self.config.grace_period.get()),
                CancellationReason::Shutdown | CancellationReason::Suspended => None,
            };
            let Some(until) = until.filter(|at| *at > time::Instant::now()) else { return };
            let mut latest = delivery.cancelled.clone();
            tokio::select! {
                _ = latest.wait_for(|stated| *stated == Some(CancellationReason::Shutdown)) => {}
                () = time::sleep_until(until) => {}
            }
        };
        let ended = tokio::select! {
            biased;
            ended = handling => Some(ended),
            () = expiring => None,
        };
        let has_timed_out = *delivery.cancelled.borrow() == Some(CancellationReason::Timeout);
        let overrun = has_timed_out.then(|| self.config.timeout_reason()).flatten();
        let outcome = match (ended, overrun) {
            (Some(Ok(Outcome::Retry { delay, reason })), overrun) => Outcome::Retry { delay, reason: reason.or(overrun) },
            (Some(Ok(outcome)), _) => outcome,
            (Some(Err(reason)), _) | (None, Some(reason)) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), reason, "Worker handler did not finish");
                Outcome::Retry { delay: None, reason: Some(reason) }
            }
            (None, None) => return None,
        };
        match delivery.settlement.into_inner() {
            Settlement::Open => Some(lease.completion(outcome)),
            Settlement::Suspended => None,
            #[cfg(feature = "postgres")]
            Settlement::Transaction(Outcome::Retry { .. }) if outcome != Outcome::Completed => Some(lease.completion(outcome)),
            #[cfg(feature = "postgres")]
            Settlement::Transaction(stored) => Some(lease.completion(stored)),
        }
    }

    async fn settle(&self, completion: Completion) {
        let Completion { id, delivery, .. } = completion;
        self.complete(completion).await.unwrap_or_else(|error| tracing::error!(job = %id, %delivery, error = %Report::new(&error), "Job outcome was not recorded"));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
