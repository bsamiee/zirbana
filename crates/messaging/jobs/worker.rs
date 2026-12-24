pub(crate) mod driver;
pub(crate) mod state_machine;

use core::future::pending;
use core::mem;
use core::num::NonZero;
use core::panic::AssertUnwindSafe;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;

use futures::future::{BoxFuture, FusedFuture, FutureExt, OptionFuture, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::{Mutex, oneshot, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use self::state_machine::{Input, Recorded, Reply};
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, Envelope, Outcome};
use crate::retry::RetryPolicy;
use crate::schedule::Schedule;
use crate::workflow::{Delivery, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Worker {
    inputs: Sender<Input>,
    slots: watch::Sender<Option<u16>>,
    events: Mutex<Receiver<Result<WorkerEvent, JobsError>>>,
    pub(crate) stopping: CancellationToken,
    grace_period: PositiveDuration,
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
    pub schedule: Option<Schedule>,
    pub lease: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(30)).unwrap() },
    pub poll_interval: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub grace_period: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(8)).unwrap() },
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
    async fn joined<T>(&self, result: Result<T, JobsError>) -> Result<T, JobsError> { self.stopped.clone().await.and(result) }

    pub async fn poll(&self, slots: u16) -> Result<WorkerEvent, JobsError> {
        let mut events = self.events.lock().await;
        let _asking = match events.try_recv() {
            Ok(event) => return event,
            Err(_) => mem::DropGuard::new(&self.slots, |asked| asked.send_modify(|demand| *demand = None)),
        };
        self.slots.send_replace(Some(slots));
        match events.recv().await {
            Some(event) => event,
            None => self.joined(Ok(WorkerEvent::Shutdown)).await,
        }
    }

    pub async fn complete(&self, completion: Completion) -> Result<(), JobsError> { self.answered(|reply| Input::Completed(completion, reply)).await.map(drop) }

    pub(crate) async fn request_step(&self, request: StepRequest) -> Recorded { self.answered(|reply| Input::StepRequested(request, reply)).await }

    async fn answered(&self, input: impl FnOnce(Reply) -> Input) -> Recorded {
        let (reply, answer) = oneshot::channel();
        drop(self.inputs.send(input(reply)).await);
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.joined(Err(JobsError::WorkerStopped { source: None })).await,
        }
    }

    pub fn shutdown(&self) { self.stopping.cancel(); }

    pub async fn close(self) -> Result<(), JobsError> { self.run(NonZero::<u16>::MIN, async {}, async |_| pending().await).await }

    pub async fn run(self, slots: NonZero<u16>, stop: impl Future<Output = ()>, process: impl AsyncFn(&Delivery<'_>) -> Outcome) -> Result<(), JobsError> {
        let worker = &self;
        let mut stop = pin!(stop.fuse());
        let mut handlers = FuturesUnordered::new();
        let mut cancellations = BTreeMap::<String, watch::Sender<Option<CancellationReason>>>::new();
        let mut failure = None;
        let ended = loop {
            let free = slots.get().saturating_sub(u16::try_from(handlers.len()).unwrap_or(u16::MAX));
            let fault = tokio::select! {
                biased;
                () = &mut stop, if !stop.is_terminated() => {
                    worker.shutdown();
                    Ok(())
                }
                Some(settled) = handlers.next() => settled,
                polled = worker.poll(free) => match polled {
                    Ok(WorkerEvent::Work(envelope)) => {
                        let (cancel, cancelled) = watch::channel(None);
                        cancellations.retain(|_, sender| !sender.is_closed());
                        cancellations.insert(envelope.lease.delivery.clone(), cancel);
                        handlers.push(worker.handle(envelope, cancelled, &process));
                        Ok(())
                    }
                    Ok(WorkerEvent::Cancel(Cancellation { lease, reason })) => {
                        cancellations.get(&lease.delivery).into_iter().for_each(|cancel| _ = cancel.send_replace(Some(reason)));
                        Ok(())
                    }
                    Ok(WorkerEvent::Shutdown) => break Ok(()),
                    Err(error) if worker.inputs.is_closed() => break Err(error),
                    Err(error) => Err(error),
                },
            };
            fault.err().into_iter().for_each(|error| {
                failure.get_or_insert(error);
                worker.shutdown();
            });
        };
        drop(cancellations);
        let settled = handlers.collect::<Vec<_>>().await;
        failure.map_or(ended, Err).and(settled.into_iter().collect())
    }

    async fn handle(&self, envelope: Envelope, cancelled: watch::Receiver<Option<CancellationReason>>, process: &impl AsyncFn(&Delivery<'_>) -> Outcome) -> Result<(), JobsError> {
        let delivery = Delivery { worker: self, envelope, cancelled, turn: Mutex::new(()), released: AtomicBool::new(false), cooperative: AtomicBool::new(false) };
        let lease = &delivery.envelope.lease;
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
            tracing::trace!(%error, "Could not attach the sender's trace to the handler span");
        }
        let mut handled = pin!(AssertUnwindSafe(async { process(&delivery).await }).catch_unwind().instrument(span));
        let ended = tokio::select! {
            biased;
            ended = &mut handled => Some(ended),
            reason = delivery.reason() => match reason {
                CancellationReason::Timeout | CancellationReason::Lost if delivery.cooperative.load(Ordering::Relaxed) => time::timeout(self.grace_period.get(), handled).await.ok(),
                CancellationReason::Timeout => None,
                CancellationReason::Lost | CancellationReason::Shutdown => return Ok(()),
            },
        };
        let outcome = ended.transpose().unwrap_or_else(|panic| {
            let message = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
            tracing::error!(job = %lease.id, delivery = %lease.delivery, ?message, "Worker handler panicked");
            None
        });
        let settling = (!delivery.released.load(Ordering::Relaxed)).then(|| self.complete(lease.completion(outcome.unwrap_or(Outcome::Retry { delay: None }))));
        match OptionFuture::from(settling).await {
            Some(Err(error)) if error.code() != Some(ErrorCode::LeaseExpired) && !matches!(error, JobsError::WorkerStopped { source: None }) => Err(error),
            _ => Ok(()),
        }
    }
}
