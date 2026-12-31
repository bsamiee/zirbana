use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::{any::Any, marker::PhantomData, panic::AssertUnwindSafe, time::Duration};
use std::error::Report;
use std::sync::{Arc, OnceLock};

use futures::future::{self, BoxFuture, FutureExt, OptionFuture, Shared, TryFutureExt};
use md5::{Digest, Md5};
use serde::{Serialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::value::to_raw_value;
use tokio::sync::{oneshot, watch};
use tracing::Instrument;
use uuid::Uuid;

use super::{Call, Link, Revocation};
use crate::errors::{JobsError, StepError};
use crate::job::{CancellationReason, Envelope, IntoOutcome, Outcome};
use crate::operation::{Action, Answer, Failure, Operation, Reservation, SignalResult};
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DELIVERIES]

#[derive(Debug)]
#[must_use = "a delivery dropped without an outcome ends its attempt"]
pub struct Delivery<'lease>(Steps, PhantomData<&'lease ()>);

impl Deref for Delivery<'_> {
    type Target = Steps;

    fn deref(&self) -> &Steps { &self.0 }
}

impl DerefMut for Delivery<'_> {
    fn deref_mut(&mut self) -> &mut Steps { &mut self.0 }
}

impl Delivery<'_> {
    pub(super) fn new(envelope: Envelope, revocation: watch::Receiver<Option<Revocation>>, link: Arc<Link>) -> Self {
        let guard = LeaseGuard { envelope, link, completion: OnceLock::new(), revocation, is_observed: AtomicBool::new(false), requests: AtomicU32::new(1) };
        Self(Steps { guard: Arc::new(guard), within: None, .. }, PhantomData)
    }

    // --- [HANDLER]

    pub async fn handle<R: IntoOutcome>(self, process: impl AsyncFnOnce(Delivery<'_>) -> R) -> Result<(), JobsError> { self.run(process).await.await }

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

    pub fn complete(self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send { self.0.guard.complete(outcome) }

    // --- [SUSPENSION]

    pub async fn sleep(self, duration: Duration) -> Result<Self, JobsError> { self.suspend(Operation::Sleep { duration }).await.map(|(resumed, IgnoredAny)| resumed) }

    pub async fn wait(self, name: &str, timeout: PositiveDuration) -> Result<(Self, SignalResult), JobsError> { self.suspend(Operation::Wait { name: name.to_owned(), timeout: timeout.get() }).await }

    async fn suspend<R: DeserializeOwned>(mut self, operation: Operation) -> Result<(Self, R), JobsError> {
        let call = self.0.call();
        let read = call.ask(Action::Open { within: None, branch: String::new(), operation }).await.and_then(|answer| call.read(answer));
        let result = call.end(read.map_err(StepError::<JobsError>::Worker))?;
        Ok((self, result))
    }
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

    pub fn cancellation(&self) -> Cancellation { Cancellation(self.guard.observe()) }

    pub async fn step<R: Serialize + DeserializeOwned, E>(&mut self, name: &str, effect: impl AsyncFnOnce(&mut Self) -> Result<R, E>) -> Result<R, StepError<E>> {
        let recorded = self.perform(Operation::Step { name: name.to_owned() }, async |call, _| {
            let result = to_raw_value(&effect(&mut call.steps()).await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
            Ok(call.ask(Action::Record { result: Some(result), receipt: None }).await?)
        });
        recorded.await
    }

    pub async fn step_external<R: Serialize + DeserializeOwned, E>(
        &mut self,
        name: &str,
        lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<Option<EffectOutcome<R>>, E>,
        dispatch: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<R>, E>,
    ) -> Result<R, StepError<E>> {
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

    pub(crate) async fn perform<R: DeserializeOwned, E>(
        &mut self,
        operation: Operation,
        effect: impl AsyncFnOnce(&OpenCall<'_>, Reservation) -> Result<Answer, StepError<E>>,
    ) -> Result<R, StepError<E>> {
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

    // --- [BRANCHES]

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

    fn branch(&mut self) -> Self {
        self.branches += 1;
        Self { guard: Arc::clone(&self.guard), within: self.within, branch: format!("{}{}/", self.branch, self.branches), .. }
    }
}

// --- [CANCELLATION]

#[derive(Debug, Clone)]
pub struct Cancellation(watch::Receiver<Option<Revocation>>);

impl Cancellation {
    pub fn reason(&self) -> Option<CancellationReason> {
        let told = (*self.0.borrow()).map(|revocation| revocation.reason);
        told.or_else(|| self.0.is_closed().then_some(CancellationReason::Lost))
    }

    pub async fn cancelled(&self) -> CancellationReason { Revocation::reached(self.0.clone(), |_| true).await }
}

// --- [LEASES]

#[derive(Debug)]
pub(crate) struct LeaseGuard {
    pub(crate) envelope: Envelope,
    pub(crate) link: Arc<Link>,
    completion: OnceLock<Shared<BoxFuture<'static, Result<(), JobsError>>>>,
    revocation: watch::Receiver<Option<Revocation>>,
    is_observed: AtomicBool,
    requests: AtomicU32,
}

impl LeaseGuard {
    pub(crate) fn observe(&self) -> watch::Receiver<Option<Revocation>> {
        self.is_observed.store(true, Ordering::Relaxed);
        self.revocation.clone()
    }

    async fn over(&self) -> CancellationReason {
        let ends = |told: Revocation| told.is_final || told.reason != CancellationReason::Shutdown && !self.is_observed.load(Ordering::Relaxed);
        Revocation::reached(self.revocation.clone(), ends).await
    }

    fn complete(&self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send + use<> {
        let completing = self.completion.get_or_init(|| {
            let (reply, answer) = oneshot::channel();
            self.tell(Call::Complete(outcome, reply));
            self.answer(answer).map_ok(drop).boxed().shared()
        });
        completing.clone()
    }

    // --- [CALLS]

    pub(crate) fn ask(&self, request: u32, action: Action) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> {
        let (reply, answer) = oneshot::channel();
        self.tell(Call::Ask { request, action, reply });
        self.answer(answer)
    }

    pub(crate) fn end(&self, request: u32, failure: Option<Failure>) { self.tell(Call::End { request, failure }); }

    fn tell(&self, call: Call) { self.link.tell(self.envelope.lease.delivery, call); }

    fn answer(&self, answer: oneshot::Receiver<Result<Answer, JobsError>>) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> {
        let (link, lease, revocation) = (Arc::clone(&self.link), self.envelope.lease, self.revocation.clone());
        async move {
            match answer.await {
                Ok(answered) => answered,
                Err(_dropped) => {
                    let told = (*revocation.borrow()).map(|revocation| revocation.reason);
                    let stopped = OptionFuture::from((told.is_none() && link.inputs.is_closed()).then(|| link.stopped.clone())).await;
                    Err(stopped.and_then(Result::err).unwrap_or_else(|| lease.revoked(told.unwrap_or(CancellationReason::Lost))))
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

    fn read<R: DeserializeOwned>(&self, answer: Answer) -> Result<R, JobsError> {
        match answer {
            Answer::Recorded(result) => Ok(serde_path_to_error::deserialize(result.as_ref())?),
            Answer::Opened(_) => Err(JobsError::InvalidStep { request: self.request }),
        }
    }

    pub(crate) fn end<T, E>(mut self, result: Result<T, StepError<E>>) -> Result<T, StepError<E>> {
        self.failure = result.as_ref().err().map(Failure::from);
        result
    }
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) {
        let failure = self.failure.take();
        self.guard().end(self.request, failure);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
