pub(crate) mod driver;
pub(crate) mod state_machine;

use core::any::Any;
use core::mem;
use core::num::NonZero;
use core::panic::AssertUnwindSafe;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use futures::future::{BoxFuture, FusedFuture, FutureExt, Shared, TryFutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::fmt::friendly::SpanPrinter;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::{Mutex, oneshot, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use self::state_machine::{Input, Recorded, Reply};
use crate::duration::PositiveDuration;
use crate::errors::JobsError;
use crate::job::{Cancellation, CancellationReason, Completion, Envelope, Outcome};
use crate::schedule::Schedule;
use crate::workflow::{Delivery, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Worker {
    inputs: UnboundedSender<Input>,
    slots: watch::Sender<Option<u16>>,
    events: Mutex<Receiver<Result<WorkerEvent, JobsError>>>,
    pub(crate) stopping: CancellationToken,
    config: Arc<WorkerConfig>,
    stopped: Shared<BoxFuture<'static, Result<(), JobsError>>>,
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<crate::Postgres>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub async fn poll(&self, slots: u16) -> Result<WorkerEvent, JobsError> {
        let mut events = self.events.lock().await;
        let _asking = match events.try_recv() {
            Ok(event) => return event,
            Err(_) => mem::DropGuard::new(&self.slots, |asked| _ = asked.send_replace(None)),
        };
        self.slots.send_replace(Some(slots));
        match events.recv().await {
            Some(event) => event,
            None => self.stopped.clone().await.map(|()| WorkerEvent::Shutdown),
        }
    }

    pub async fn complete(&self, completion: Completion) -> Result<(), JobsError> { self.answered(|reply| Input::Completed(completion, reply)).await.map(drop) }

    pub(crate) async fn request_step(&self, request: StepRequest) -> Recorded { self.answered(|reply| Input::StepRequested(request, reply)).await }

    async fn answered(&self, input: impl FnOnce(Reply) -> Input) -> Recorded {
        let (reply, answer) = oneshot::channel();
        drop(self.inputs.send(input(reply)));
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.stopped.clone().await.and(Err(JobsError::WorkerStopped { source: None })),
        }
    }

    pub fn shutdown(&self) { self.stopping.cancel(); }

    pub async fn close(self) -> Result<(), JobsError> {
        let stopped = self.stopped.clone();
        drop(self);
        stopped.await
    }

    pub async fn run<R: Into<Outcome>>(self, slots: NonZero<u16>, stop: impl Future<Output = ()>, process: impl AsyncFn(&Delivery<'_>) -> R) -> Result<(), JobsError> {
        let mut stop = pin!(stop.fuse());
        let (mut handling, mut settling) = (FuturesUnordered::new(), FuturesUnordered::new());
        let mut cancellations = BTreeMap::<Uuid, watch::Sender<Option<CancellationReason>>>::new();
        let mut failure = None;
        let ended = loop {
            let free = slots.get().saturating_sub(u16::try_from(handling.len()).unwrap_or(u16::MAX));
            tokio::select! {
                biased;
                () = &mut stop, if !stop.is_terminated() => self.shutdown(),
                Some(handled) = handling.next() => {
                    let (delivery, completion): (Uuid, Option<Completion>) = handled;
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
                    Ok(WorkerEvent::Shutdown) => break Ok(()),
                    Err(error) if self.inputs.is_closed() => break Err(error),
                    Err(error) => {
                        failure.get_or_insert(error);
                        self.shutdown();
                    }
                },
            }
        };
        drop(cancellations);
        settling.collect::<()>().await;
        handling.map(drop).collect::<()>().await;
        failure.map_or(ended, Err)
    }

    async fn handle<R: Into<Outcome>>(&self, envelope: Envelope, cancelled: watch::Receiver<Option<CancellationReason>>, process: &impl AsyncFn(&Delivery<'_>) -> R) -> Option<Completion> {
        let delivery = Delivery { worker: self, envelope, cancelled, turn: Mutex::new(()), released: AtomicBool::new(false), cooperative: AtomicBool::new(false) };
        let (lease, mut latest) = (delivery.envelope.lease, delivery.cancelled.clone());
        let span = tracing::info_span!(
            "process work",
            otel.kind = "consumer",
            messaging.operation.name = "process",
            messaging.message.id = %lease.id,
            messaging.delivery.attempt = lease.attempt.get(),
            delivery = %lease.delivery,
            position = delivery.envelope.position,
        );
        if let Err(error) = delivery.envelope.continue_trace(&span) {
            tracing::trace!(error = %Report::new(&error), "Could not attach the sender's trace to the handler span");
        }
        let mut handled = pin!(AssertUnwindSafe(async { Into::<Outcome>::into(process(&delivery).await) }).catch_unwind().map_err(|payload| panicked(&*payload)).instrument(span));
        let ended = tokio::select! {
            biased;
            ended = &mut handled => Some(ended),
            reason = delivery.reason() => {
                let grace = if delivery.cooperative.load(Ordering::Relaxed) { self.config.grace_period.get() } else { Duration::ZERO };
                let limit = self.config.timeout.filter(|_| reason == CancellationReason::Timeout);
                let overrun = limit.map(|limit| format!("ran longer than {}", SpanPrinter::new().unsigned_duration_to_string(&limit.get())));
                tokio::select! {
                    biased;
                    Ok(_) = latest.wait_for(|stated| *stated == Some(CancellationReason::Shutdown)) => None,
                    ended = &mut handled => Some(ended.map(|outcome| match outcome {
                        Outcome::Retry { delay, reason: None } => Outcome::Retry { delay, reason: overrun },
                        stated => stated,
                    })),
                    () = time::sleep(grace) => overrun.map(Err),
                }
            }
        };
        let outcome = ended?.unwrap_or_else(|reason| {
            tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), reason, "Worker handler did not finish");
            Outcome::Retry { delay: None, reason: Some(reason) }
        });
        (!delivery.released.load(Ordering::Relaxed)).then(|| lease.completion(outcome))
    }

    async fn settle(&self, completion: Completion) {
        let Completion { id, delivery, .. } = completion;
        self.complete(completion).await.unwrap_or_else(|error| tracing::error!(job = %id, %delivery, error = %Report::new(&error), "Job outcome was not recorded"));
    }
}

fn panicked(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
