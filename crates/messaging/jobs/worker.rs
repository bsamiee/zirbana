pub(crate) mod driver;
pub(crate) mod state_machine;

use core::mem;
use core::num::NonZero;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::{Mutex, oneshot, watch};
use tokio::task::JoinError;
use tokio::time;
use tracing::Instrument;

use self::state_machine::Input;
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, Envelope, Outcome};
use crate::retry::RetryPolicy;
use crate::schedule::{MissedTimes, Schedule};
use crate::workflow::{Delivery, HandlerRequest, HandlerResponse, cancellation_reason};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Worker {
    pub(crate) inputs: Sender<Input>,
    slots: watch::Sender<Option<u16>>,
    events: Mutex<Receiver<Result<WorkerEvent, JobsError>>>,
    pub(crate) shutdown: watch::Sender<Option<Shutdown>>,
    stopped: Shared<BoxFuture<'static, Result<(), Arc<JoinError>>>>,
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<crate::postgres::Postgres>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub timeout: Option<PositiveDuration>,
    pub retry: RetryPolicy,
    pub version: Option<String>,
    pub schedule: Option<Schedule>,
    pub missed: MissedTimes,
    pub lease: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(30)).unwrap() },
    pub poll_interval: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum WorkerEvent {
    Work(Envelope),
    Cancel(Cancellation),
    Shutdown,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Poll {
    pub slots: u16,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct Shutdown {
    pub grace_period: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(8)).unwrap() },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    async fn joined<T>(&self, result: Result<T, JobsError>) -> Result<T, JobsError> { self.stopped.clone().await.map_err(|source| JobsError::WorkerStopped { source: Some(source) }).and(result) }

    pub async fn poll(&self, Poll { slots }: Poll) -> Result<WorkerEvent, JobsError> {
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

    pub async fn complete(&self, completion: Completion) -> Result<(), JobsError> { self.answered(|reply| Input::Completed { completion, reply }).await }

    pub async fn handle(&self, request: HandlerRequest) -> Result<HandlerResponse, JobsError> { self.answered(|reply| Input::HandlerRequested { request, reply }).await }

    pub(crate) async fn answered<T>(&self, input: impl FnOnce(oneshot::Sender<Result<T, JobsError>>) -> Input) -> Result<T, JobsError> {
        let (reply, answer) = oneshot::channel();
        drop(self.inputs.send(input(reply)).await);
        match answer.await {
            Ok(answered) => answered,
            Err(_ended) => self.joined(Err(JobsError::WorkerStopped { source: None })).await,
        }
    }

    pub fn shutdown(&self, shutdown: Shutdown) { self.shutdown.send_if_modified(|requested| requested.replace(requested.unwrap_or(shutdown)).is_none()); }

    pub async fn close(self, shutdown: Shutdown) -> Result<(), JobsError> {
        self.shutdown(shutdown);
        let mut failure = None;
        while !self.inputs.is_closed() {
            failure = failure.or(self.poll(Poll { slots: 0 }).await.err());
        }
        self.joined(failure.map_or(Ok(()), Err)).await
    }

    pub async fn run<T: DeserializeOwned>(
        self,
        slots: NonZero<u16>,
        shutdown: Shutdown,
        stop: impl Future<Output = ()>,
        process: impl AsyncFn(&Delivery<'_, Result<T, serde_path_to_error::Error<serde_json::Error>>>) -> Outcome,
    ) -> Result<(), JobsError> {
        let worker = &self;
        let mut stop = core::pin::pin!(stop);
        let mut handlers = FuturesUnordered::new();
        let mut cancellation = BTreeMap::<String, watch::Sender<Option<CancellationReason>>>::new();
        let mut failure = None;
        let mut stopping = false;
        let settlement_fault = |settled: Result<(), JobsError>, shutting_down: bool| {
            settled.err().filter(|error| error.code() != Some(ErrorCode::LeaseExpired) && !(shutting_down && matches!(error, JobsError::WorkerStopped { source: None })))
        };
        let dispatched = |envelope: Envelope, cancelled: watch::Receiver<Option<CancellationReason>>| {
            let process = &process;
            async move {
                let delivery =
                    Delivery { worker, envelope: envelope.into_decoded(), cancelled: cancelled.clone(), turn: Mutex::new(()), released: AtomicBool::new(false), cooperative: AtomicBool::new(false) };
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
                let handled = AssertUnwindSafe(async { process(&delivery).await }).catch_unwind().instrument(span);
                let mut handled = core::pin::pin!(handled);
                let completed = |result: Result<Outcome, Box<dyn core::any::Any + Send>>| {
                    result.unwrap_or_else(|panic| {
                        let message = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
                        tracing::error!(job = %lease.id, delivery = %lease.delivery, ?message, "Worker handler panicked");
                        Outcome::Failed
                    })
                };
                let mut hard_stop = cancelled.clone();
                let result = tokio::select! {
                    biased;
                    result = &mut handled => Some(completed(result)),
                    reason = cancellation_reason(cancelled) => match reason {
                        CancellationReason::Timeout if delivery.cooperative.load(Ordering::Relaxed) => tokio::select! {
                            result = time::timeout(shutdown.grace_period.get(), handled) => Some(result.map_or(Outcome::Retry { delay: None }, completed)),
                            _ = hard_stop.wait_for(|reason_update| matches!(reason_update, Some(CancellationReason::Shutdown | CancellationReason::Lost))) => None,
                        },
                        CancellationReason::Timeout => Some(Outcome::Retry { delay: None }),
                        CancellationReason::Shutdown | CancellationReason::Lost => None,
                    },
                };
                let settled = match result {
                    Some(outcome) if !delivery.released.load(Ordering::Relaxed) =>
                        worker.complete(lease.completion(outcome)).await.inspect(|()| tracing::debug!(job = %lease.id, ?outcome, "Work settled")),
                    Some(_) | None => Ok(()),
                };
                (lease.delivery.clone(), settled)
            }
        };
        let mut polling = None;
        let mut requested = 0;
        loop {
            let available = slots.get().saturating_sub(u16::try_from(handlers.len()).unwrap_or(u16::MAX));
            let capacity = available * u16::from(!stopping);
            if (requested == 0 && capacity > 0) || (stopping && requested > 0) {
                polling = None;
            }
            let poll = polling.get_or_insert_with(|| {
                requested = capacity;
                Box::pin(worker.poll(Poll { slots: capacity }))
            });
            let fault = tokio::select! {
                biased;
                () = &mut stop, if !stopping => {
                    stopping = true;
                    worker.shutdown(shutdown);
                    None
                }
                Some((delivery, settled)) = handlers.next() => {
                    cancellation.remove(&delivery);
                    settlement_fault(settled, stopping)
                }
                polled = poll => {
                    polling = None;
                    match polled {
                        Ok(WorkerEvent::Work(envelope)) => {
                            let (cancel, cancelled) = watch::channel(None);
                            cancellation.insert(envelope.lease.delivery.clone(), cancel);
                            handlers.push(dispatched(envelope, cancelled));
                            None
                        }
                        Ok(WorkerEvent::Cancel(cancel)) => {
                            cancellation.get(&cancel.lease.delivery).into_iter().for_each(|waiting| {
                                waiting.send_replace(Some(cancel.reason));
                            });
                            None
                        }
                        Ok(WorkerEvent::Shutdown) => break,
                        Err(error) => {
                            if worker.inputs.is_closed() {
                                return Err(error);
                            }
                            Some(error)
                        }
                    }
                },
            };
            fault.into_iter().for_each(|error| {
                failure.get_or_insert(error);
                stopping = true;
                worker.shutdown(shutdown);
            });
        }
        drop(cancellation);
        let result = handlers.fold(failure, async |prior, (_, outcome)| prior.or_else(|| settlement_fault(outcome, true))).await;
        worker.joined(result.map_or(Ok(()), Err)).await
    }
}
