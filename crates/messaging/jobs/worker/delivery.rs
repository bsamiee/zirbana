use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::{any::Any, marker::PhantomData, panic::AssertUnwindSafe, time::Duration};
use std::error::Report;
use std::sync::Arc;

use futures::future::{self, FutureExt, Shared};
use md5::{Digest, Md5};
use serde::{Serialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::value::to_raw_value;
use tokio::sync::oneshot::{self, error::RecvError};
use tokio::sync::watch;
use tracing::Instrument;
use uuid::Uuid;

use super::{Call, Input, Link};
use crate::errors::JobsError;
use crate::job::{CancellationReason, Envelope, IntoOutcome, Outcome};
use crate::operation::{Action, Answer, Failure, Operation, Reservation, SignalResult};
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "a delivery dropped without an outcome ends its attempt"]
pub struct Delivery<'lease>(Steps, PhantomData<&'lease ()>);

impl Delivery<'_> {
    pub(super) fn new(envelope: Envelope, revocation: watch::Receiver<Option<CancellationReason>>, settled: oneshot::Receiver<Result<(), JobsError>>, link: Arc<Link>) -> Self {
        let guard = LeaseGuard { envelope, link, cancellation: Cancellation(revocation), settled: settled.shared(), is_observed: AtomicBool::new(false), requests: AtomicU32::new(1) };
        Self(Steps { guard: Arc::new(guard), within: None, .. }, PhantomData)
    }

    pub async fn handle<R: IntoOutcome>(self, process: impl AsyncFnOnce(Delivery<'_>) -> R) -> Result<(), JobsError> { self.run(process).await.await }
    pub fn complete(self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send { self.0.guard.complete(outcome) }
    pub async fn sleep(self, duration: Duration) -> Result<Self, JobsError> { self.suspend(Operation::Sleep { duration }).await.map(|(resumed, IgnoredAny)| resumed) }
    pub async fn wait(self, name: &str, timeout: PositiveDuration) -> Result<(Self, SignalResult), JobsError> { self.suspend(Operation::Wait { name: name.to_owned(), timeout: timeout.get() }).await }

    pub(super) async fn run<R: IntoOutcome>(self, process: impl AsyncFnOnce(Delivery<'_>) -> R) -> impl Future<Output = Result<(), JobsError>> + Send {
        let guard = Arc::clone(&self.0.guard);
        let lease = guard.envelope.lease;
        let span = tracing::info_span!(
            "process work",
            otel.kind = "consumer",
            messaging.operation.name = "process",
            messaging.message.id = %lease.id,
            messaging.delivery.attempt = lease.attempt.get(),
            delivery = %lease.delivery,
            position = guard.envelope.position,
        );
        guard.envelope.continue_trace(&span).unwrap_or_else(|error| tracing::trace!(error = %Report::new(&error), "Could not attach the sender's trace to the handler span"));
        let handling = AssertUnwindSafe(async { process(self).await.into_outcome() }).catch_unwind().instrument(span);
        let outcome = tokio::select! {
            biased;
            handled = handling => handled.unwrap_or_else(|payload| {
                let reason = panic_message(&*payload);
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), reason, "Worker handler panicked");
                Outcome::Retry { delay: None, reason: Some(reason) }
            }),
            reason = guard.over() => {
                if matches!(reason, CancellationReason::Timeout | CancellationReason::Expired) {
                    tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %reason, "Worker handler ran past its limit");
                }
                Outcome::Retry { delay: None, reason: None }
            }
        };
        guard.complete(outcome)
    }

    async fn suspend<R: DeserializeOwned>(mut self, operation: Operation) -> Result<(Self, R), JobsError> {
        let result = self.0.perform::<_, JobsError>(operation, async |_, reservation| Ok(Answer::Opened(reservation))).await?;
        Ok((self, result))
    }
}

impl Deref for Delivery<'_> {
    type Target = Steps;

    fn deref(&self) -> &Steps { &self.0 }
}

impl DerefMut for Delivery<'_> {
    fn deref_mut(&mut self) -> &mut Steps { &mut self.0 }
}

// --- [STEPS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome<R> {
    Applied { result: R, receipt: Option<String> },
    Unknown { receipt: Option<String> },
}

#[derive(Debug)]
pub struct Steps {
    pub(crate) guard: Arc<LeaseGuard>,
    within: Option<u32>,
    branch: String = String::new(),
    branches: u32 = 0,
}

impl Steps {
    pub fn envelope(&self) -> &Envelope { &self.guard.envelope }

    pub fn idempotency_key(&self, name: &str) -> Uuid {
        let id = self.guard.envelope.lease.id;
        Uuid::from_bytes(Md5::digest(format!("{id}/key:{name}")).into())
    }

    pub fn cancellation(&self) -> Cancellation {
        self.guard.is_observed.store(true, Ordering::Relaxed);
        self.guard.cancellation.clone()
    }

    pub async fn step<R: Serialize + DeserializeOwned, E: From<JobsError>>(&mut self, name: &str, effect: impl AsyncFnOnce(&mut Self) -> Result<R, E>) -> Result<R, E> {
        let recorded = self.perform(Operation::Step { name: name.to_owned() }, async |call, _| {
            let result = to_raw_value(&effect(&mut call.steps()).await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
            Ok(call.ask(Action::Record { result: Some(result), receipt: None }).await?)
        });
        recorded.await
    }

    pub async fn step_external<R: Serialize + DeserializeOwned, E: From<JobsError>>(
        &mut self,
        name: &str,
        lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<Option<EffectOutcome<R>>, E>,
        dispatch: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<R>, E>,
    ) -> Result<R, E> {
        let recorded = self.perform(Operation::Effect { name: name.to_owned() }, async |call, Reservation { key, unknown, receipt: saved }| {
            let earlier = if unknown { lookup(key, saved.as_deref()).await.map_err(StepError::Handler)? } else { None };
            let outcome = match earlier {
                Some(earlier) => earlier,
                None => {
                    call.ask(Action::Prepare).await?;
                    dispatch(key).await.map_err(StepError::Handler)?
                }
            };
            let (result, received) = match outcome {
                EffectOutcome::Applied { result, receipt } => (Some(to_raw_value(&result)), receipt),
                EffectOutcome::Unknown { receipt } => (None, receipt),
            };
            let (result, unencodable) = result.transpose().map_or_else(|error| (None, Some(JobsError::from(error))), |result| (result, None));
            let (receipt, source) = match call.ask(Action::Record { result, receipt: received.clone() }).await {
                Ok(Answer::Opened(Reservation { receipt, .. })) => (receipt, unencodable),
                Ok(answer @ Answer::Recorded(_)) => return Ok(answer),
                Err(error) => (received.or(saved), Some(error)),
            };
            Err(JobsError::ExternalUnknown { key, receipt, source: source.map(Arc::new) }.into())
        });
        recorded.await
    }

    pub async fn join<A, B>(&mut self, first: impl AsyncFnOnce(&mut Self) -> A, second: impl AsyncFnOnce(&mut Self) -> B) -> (A, B) {
        let [mut left, mut right] = [self.branch(), self.branch()];
        future::join(first(&mut left), second(&mut right)).await
    }

    pub async fn join_all<T>(&mut self, branches: impl IntoIterator<Item = impl AsyncFnOnce(&mut Self) -> T>) -> Vec<T> {
        let running = branches.into_iter().map(|branch| {
            let mut steps = self.branch();
            async move { branch(&mut steps).await }
        });
        future::join_all(running).await
    }

    pub(crate) async fn perform<R: DeserializeOwned, E: From<JobsError>>(
        &mut self,
        operation: Operation,
        effect: impl AsyncFnOnce(&OpenCall<'_>, Reservation) -> Result<Answer, StepError<E>>,
    ) -> Result<R, E> {
        let call = self.call();
        let performing = async {
            let answer = match call.ask(Action::Open { within: call.steps.within, branch: call.steps.branch.clone(), operation }).await? {
                Answer::Opened(reservation) => effect(&call, reservation).await?,
                recorded @ Answer::Recorded(_) => recorded,
            };
            Ok(call.read(answer)?)
        };
        let performed = performing.await;
        call.end(performed)
    }

    pub(crate) fn call(&mut self) -> OpenCall<'_> {
        let request = self.guard.requests.fetch_add(1, Ordering::Relaxed);
        OpenCall { steps: self, request, failure: Some(Failure::default()) }
    }

    fn branch(&mut self) -> Self {
        self.branches += 1;
        Self { guard: Arc::clone(&self.guard), within: self.within, branch: format!("{}{}/", self.branch, self.branches), .. }
    }
}

#[derive(Debug, Clone)]
pub struct Cancellation(pub(crate) watch::Receiver<Option<CancellationReason>>);

impl Cancellation {
    pub fn reason(&self) -> Option<CancellationReason> {
        let told = *self.0.borrow();
        told.or_else(|| self.0.is_closed().then_some(CancellationReason::Lost))
    }

    pub async fn cancelled(&self) -> CancellationReason { self.reached(|_| true).await }

    async fn reached(&self, is_awaited: impl Fn(CancellationReason) -> bool) -> CancellationReason {
        drop(self.0.clone().wait_for(|told| told.is_some_and(&is_awaited)).await);
        self.reason().unwrap_or(CancellationReason::Lost)
    }
}

// --- [LEASES]

#[derive(Debug)]
pub(crate) struct LeaseGuard {
    pub(crate) envelope: Envelope,
    pub(crate) link: Arc<Link>,
    cancellation: Cancellation,
    settled: Shared<oneshot::Receiver<Result<(), JobsError>>>,
    is_observed: AtomicBool,
    requests: AtomicU32,
}

impl LeaseGuard {
    pub(crate) fn ask(&self, request: u32, action: Action) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> {
        let (reply, answer) = oneshot::channel();
        self.tell(Call::Ask { request, action, reply });
        self.answered(answer)
    }

    pub(crate) fn end(&self, request: u32, failure: Option<Failure>) { self.tell(Call::End { request, failure }); }

    async fn over(&self) -> CancellationReason { self.cancellation.reached(|reason| reason != CancellationReason::Shutdown && !self.is_observed.load(Ordering::Relaxed)).await }

    fn complete(&self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send + use<> {
        self.tell(Call::Complete(outcome));
        self.answered(self.settled.clone())
    }

    fn tell(&self, call: Call) { self.link.tell(Input::Called { delivery: self.envelope.lease.delivery, call }); }

    fn answered<T: Send, Replied: Future<Output = Result<Result<T, JobsError>, RecvError>> + Send>(&self, reply: Replied) -> impl Future<Output = Result<T, JobsError>> + Send + use<T, Replied> {
        let (link, lease, Cancellation(revocation)) = (Arc::clone(&self.link), self.envelope.lease, self.cancellation.clone());
        async move {
            match reply.await {
                Ok(answer) => answer,
                Err(_dropped) => {
                    let told = *revocation.borrow();
                    let revoked = Err(lease.revoked(told.unwrap_or(CancellationReason::Lost)));
                    if told.is_none() && link.inputs.is_closed() { link.stopped.clone().await.and(revoked) } else { revoked }
                }
            }
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) { self.tell(Call::Leave); }
}

#[derive(Debug)]
pub(crate) struct OpenCall<'steps> {
    steps: &'steps mut Steps,
    request: u32,
    failure: Option<Failure>,
}

impl OpenCall<'_> {
    pub(crate) fn guard(&self) -> &LeaseGuard { &self.steps.guard }
    pub(crate) fn ask(&self, action: Action) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> { self.guard().ask(self.request, action) }
    pub(crate) fn steps(&self) -> Steps { Steps { guard: Arc::clone(&self.steps.guard), within: Some(self.request), .. } }

    pub(crate) fn end<T, E: From<JobsError>>(mut self, result: Result<T, StepError<E>>) -> Result<T, E> {
        let (failure, ended) = match result {
            Ok(value) => (None, Ok(value)),
            Err(StepError::Worker(error)) => (Some(Failure::from(&error)), Err(error.into())),
            Err(StepError::Handler(error)) => (Some(Failure::default()), Err(error)),
        };
        self.failure = failure;
        ended
    }

    fn read<R: DeserializeOwned>(&self, answer: Answer) -> Result<R, JobsError> {
        match answer {
            Answer::Recorded(result) => Ok(serde_path_to_error::deserialize(result.as_ref())?),
            Answer::Opened(_) => Err(JobsError::InvalidStep { request: self.request }),
        }
    }
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) {
        let failure = self.failure.take();
        self.guard().end(self.request, failure);
    }
}

#[derive(Debug, derive_more::From)]
pub(crate) enum StepError<E> {
    #[from]
    Worker(JobsError),
    Handler(E),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
