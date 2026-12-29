use core::time::Duration;
use core::{any::Any, mem::DropGuard, num::NonZero, panic::AssertUnwindSafe, pin::pin};
use std::error::Report;
use std::sync::{Arc, Weak, nonpoison::Mutex};

use futures::future::{BoxFuture, FutureExt, Shared, TryFutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use jiff::{Timestamp, fmt::friendly::SpanPrinter};
use serde::{Deserialize, Serialize};
use serde_json::value::to_raw_value;
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::{self, oneshot, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use self::attempt::{Call, Cancellation};
use self::state_machine::{Input, WorkerState};
use crate::delivery::Delivery;
use crate::errors::JobsError;
use crate::job::{CancellationReason, DeadLetterCause, Lease, Outcome};
use crate::message::MessageSchema;
use crate::schedule::{PositiveDuration, Schedule, truncate_interval};
use crate::store::DeliveryChange;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attempt;
mod driver;
mod state_machine;
pub(crate) mod workflow;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub message: Option<MessageSchema>,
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

    fn retry_interval(&self) -> Duration { self.poll_interval.get().min(self.lease.get() / 4) }

    #[cfg(feature = "postgres")]
    fn busy_interval(&self, refusals: u32) -> Duration { self.retry_interval().min(Duration::from_millis(5).saturating_mul(2_u32.saturating_pow(refusals))) }

    fn check_schedules(&self) -> Result<(), JobsError> {
        let (Some(message), Some(schedule)) = (&self.message, self.schedules.first()) else { return Ok(()) };
        message.check(&to_raw_value(&Timestamp::UNIX_EPOCH)?).map_err(|source| JobsError::RefusedSchedule { schedule: Box::new(schedule.clone()), source })
    }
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
    fn settle(&self, lease: &Lease, outcome: Outcome) -> DeliveryChange {
        match outcome {
            Outcome::Completed => DeliveryChange::Done,
            Outcome::Failed { reason } => DeliveryChange::Dead { cause: DeadLetterCause::Failed, reason },
            Outcome::Diverged => DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None },
            Outcome::Retry { delay, reason } => self.retry(lease, delay, reason, DeadLetterCause::Attempts),
        }
    }

    fn retry(&self, lease: &Lease, delay: Option<Duration>, reason: Option<String>, exhausted: DeadLetterCause) -> DeliveryChange {
        if lease.attempt < self.attempts {
            DeliveryChange::Retry { delay: truncate_interval(delay.unwrap_or_else(|| self.backoff(lease))), reason }
        } else {
            DeliveryChange::Dead { cause: exhausted, reason }
        }
    }

    fn backoff(&self, lease: &Lease) -> Duration {
        let doubled = self.initial.get().as_micros().saturating_mul(2_u128.saturating_pow(lease.attempt.get() - 1));
        let longest = doubled.min(self.cap.get().as_micros());
        let share = u128::from(self.jitter) * (lease.id.as_u128() % (1 << u32::BITS));
        let earlier = (longest / 2 * share) >> u32::BITS;
        Duration::from_micros(u64::try_from(longest - earlier).unwrap_or(u64::MAX))
    }
}

// --- [WORKERS]

#[derive(Debug)]
pub struct Worker {
    id: Uuid,
    link: Arc<Link>,
    draining: watch::Receiver<Option<Draining>>,
    slots: watch::Sender<Option<u16>>,
    state: Weak<Mutex<WorkerState>>,
    readiness: sync::Mutex<Receiver<()>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draining {
    pub handling: Vec<Uuid>,
    pub settling: Vec<Uuid>,
    pub leasing: bool,
    pub handling_until: time::Instant,
    pub shutdown_until: time::Instant,
}

#[derive(Debug)]
pub(crate) struct Link {
    inputs: UnboundedSender<Input>,
    pub(crate) stopping: CancellationToken,
    stopped: Shared<BoxFuture<'static, Result<(), JobsError>>>,
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<crate::Postgres>,
}

impl Link {
    pub(crate) fn tell(&self, delivery: Uuid, call: Call) { drop(self.inputs.send(Input::Called { delivery, call })); }

    pub(crate) async fn answer<T>(self: Arc<Self>, lease: Lease, answer: oneshot::Receiver<Result<T, JobsError>>) -> Result<T, JobsError> {
        match answer.await {
            Ok(answered) => answered,
            Err(_dropped) if self.inputs.is_closed() => self.stopped.clone().await.and(Err(lease.lost())),
            Err(_dropped) => Err(lease.lost()),
        }
    }
}

impl Worker {
    #[must_use]
    pub const fn id(&self) -> Uuid { self.id }

    #[must_use]
    pub fn draining(&self) -> watch::Receiver<Option<Draining>> { self.draining.clone() }

    pub async fn poll(&self, slots: u16) -> Result<Option<Delivery>, JobsError> {
        let mut readiness = self.readiness.lock().await;
        let _polling = DropGuard::new(&self.slots, |asked| _ = asked.send_replace(None));
        self.slots.send_replace(Some(slots));
        while readiness.recv().await.is_some() {
            let Some(state) = self.state.upgrade() else { break };
            let available = NonZero::new(slots).filter(|_| !self.link.stopping.is_cancelled());
            let event = state.lock().next_event(time::Instant::now(), available);
            let Some(event) = event else { continue };
            return event.map(|(envelope, cancellation)| Some(Delivery::new(envelope, cancellation, Arc::clone(&self.link))));
        }
        self.link.stopped.clone().await.map(|()| None)
    }

    pub fn shutdown(&self) { self.link.stopping.cancel(); }

    pub async fn close(self) -> Result<(), JobsError> {
        self.shutdown();
        let stopped = self.link.stopped.clone();
        drop(self);
        stopped.await
    }

    pub async fn run<R: Into<Outcome>>(self, slots: NonZero<u16>, stop: impl Future<Output = ()>, process: impl AsyncFn(&Delivery) -> R) -> Result<(), JobsError> {
        let mut stop = pin!(stop.fuse());
        let (mut handling, mut settling) = (FuturesUnordered::new(), FuturesUnordered::new());
        let mut ended = Ok(());
        loop {
            let free = slots.get().saturating_sub(u16::try_from(handling.len()).unwrap_or(u16::MAX));
            tokio::select! {
                biased;
                () = &mut stop => self.shutdown(),
                Some(handled) = handling.next() => settling.extend(Option::map(handled, settle)),
                Some(()) = settling.next() => {}
                polled = self.poll(free) => match polled {
                    Ok(Some(delivery)) => handling.push(handle(delivery, &process)),
                    Ok(None) => break,
                    Err(error) => {
                        ended = ended.and(Err(error));
                        if self.link.inputs.is_closed() {
                            break;
                        }
                        self.shutdown();
                    }
                },
            }
        }
        settling.collect::<()>().await;
        handling.map(drop).collect::<()>().await;
        ended
    }
}

impl Drop for Worker {
    fn drop(&mut self) { drop(self.link.inputs.send(Input::Abandoned)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn handle<R: Into<Outcome>>(delivery: Delivery, process: &impl AsyncFn(&Delivery) -> R) -> Option<(Delivery, Outcome)> {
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
    let handled = tokio::select! {
        biased;
        handled = handling => Some(handled),
        () = delivery.expired() => None,
    };
    let cancellation = *delivery.cancellation.borrow();
    let outcome = match (handled, cancellation) {
        (_, Some(Cancellation { reason: CancellationReason::Suspended, .. })) => None,
        (Some(handled), _) => Some(handled.unwrap_or_else(|reason| {
            tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), reason, "Worker handler panicked");
            Outcome::Retry { delay: None, reason: Some(reason) }
        })),
        (None, cancellation) => {
            let overrun = cancellation.filter(|cancellation| cancellation.reason == CancellationReason::Timeout);
            overrun.inspect(|_| tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), "Worker handler ran longer than its timeout"));
            overrun.filter(|cancellation| cancellation.until > Some(time::Instant::now())).map(|_| Outcome::Retry { delay: None, reason: None })
        }
    };
    outcome.map(|outcome| (delivery, outcome))
}

async fn settle((delivery, outcome): (Delivery, Outcome)) {
    let lease = delivery.envelope.lease;
    delivery.complete(outcome).await.unwrap_or_else(|error| tracing::error!(job = %lease.id, delivery = %lease.delivery, error = %Report::new(&error), "Job outcome was not recorded"));
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
