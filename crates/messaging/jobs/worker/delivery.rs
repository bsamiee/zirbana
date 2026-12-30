use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::{any::Any, future::ready, marker::PhantomData, mem::ManuallyDrop, panic::AssertUnwindSafe, time::Duration};
use std::{error::Report, sync::Arc};

use futures::future::{self, Either, FutureExt, OptionFuture, TryFutureExt};
use md5::{Digest, Md5};
use serde::{Serialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::value::to_raw_value;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use super::{Call, Link, Revocation};
use crate::errors::{Failure, JobsError, Pause, StepError};
use crate::job::{CancellationReason, Envelope, IntoOutcome, Outcome};
use crate::operation::{Action, Answer, Operation, Reservation, SignalResult};
use crate::schedule::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DELIVERIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    Recorded,
    Suspended,
    Revoked(CancellationReason),
}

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
        let guard = LeaseGuard { envelope, link, revocation, is_observed: AtomicBool::new(false), is_completed: AtomicBool::new(false), requests: AtomicU32::new(1) };
        Self(Steps { guard: Arc::new(guard), within: None, .. }, PhantomData)
    }

    // --- [HANDLER]

    pub async fn handle<R: IntoOutcome>(self, process: impl AsyncFnOnce(Delivery<'_>) -> R) -> Result<Settlement, JobsError> { self.run(process).await.await }

    pub(super) async fn run<R: IntoOutcome>(self, process: impl AsyncFnOnce(Delivery<'_>) -> R) -> impl Future<Output = Result<Settlement, JobsError>> + Send {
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
        let handled = tokio::select! {
            biased;
            handled = handling => Ok(handled),
            revocation = guard.over() => Err(revocation),
        };
        let ended = match handled {
            Ok(Ok(outcome)) => Either::Left(outcome),
            Ok(Err(payload)) => {
                let reason = panic_message(&*payload);
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), reason, "Worker handler panicked");
                Either::Left(Outcome::Retry { delay: None, reason: Some(reason) })
            }
            Err(Revocation { reason: reason @ (CancellationReason::Timeout | CancellationReason::Expired), until }) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %reason, "Worker handler ran past its limit");
                if until > Instant::now() { Either::Left(Outcome::Retry { delay: None, reason: None }) } else { Either::Right(Ok(Settlement::Revoked(reason))) }
            }
            Err(Revocation { reason: CancellationReason::Shutdown, .. }) => Either::Right(Ok(Settlement::Revoked(CancellationReason::Shutdown))),
            Err(Revocation { reason: CancellationReason::Suspended, .. }) => Either::Right(Ok(Settlement::Suspended)),
            Err(Revocation { reason: CancellationReason::Lost, .. }) => Either::Right(Err(lease.lost())),
        };
        match ended {
            Either::Left(outcome) => Either::Left(guard.complete(outcome)),
            Either::Right(Ok(_)) if guard.is_completed.load(Ordering::Relaxed) => Either::Right(ready(Ok(Settlement::Recorded))),
            Either::Right(settlement) => Either::Right(ready(settlement)),
        }
    }

    pub fn complete(self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send { self.0.guard.complete(outcome).map_ok(drop) }

    // --- [SUSPENSION]

    pub async fn sleep(self, duration: Duration) -> Result<Self, Pause> { self.suspend(Operation::Sleep { duration }).await.map(|(resumed, IgnoredAny)| resumed) }

    pub async fn wait(self, name: &str, timeout: PositiveDuration) -> Result<(Self, SignalResult), Pause> { self.suspend(Operation::Wait { name: name.to_owned(), timeout: timeout.get() }).await }

    async fn suspend<R: DeserializeOwned>(mut self, operation: Operation) -> Result<(Self, R), Pause> {
        let call = self.0.call();
        let guard = call.guard();
        let answer = guard.ask(call.request, Action::Open { within: None, branch: String::new(), operation }).await;
        let read = match answer {
            Ok(answer) => guard.read(answer),
            Err(Pause::Failed(error)) => Err(error),
            Err(Pause::Suspended) => return Err(Pause::Suspended),
        };
        let result = call.end(read)?;
        Ok((self, result))
    }
}

// --- [STEPS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome<R> {
    Applied { result: R, receipt: Option<String> },
    Absent,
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
    #[must_use]
    pub fn envelope(&self) -> &Envelope { &self.guard.envelope }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> Uuid {
        let id = self.guard.envelope.lease.id.hyphenated();
        Uuid::from_bytes(Md5::new().chain_update(id.encode_lower(&mut Uuid::encode_buffer()).as_bytes()).chain_update(b"/key:").chain_update(name).finalize().into())
    }

    #[must_use]
    pub fn cancellation(&self) -> Cancellation { Cancellation { revocation: self.guard.observe(), stopping: self.guard.link.stopping.clone() } }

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
        lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<EffectOutcome<R>, E>,
        dispatch: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<R>, E>,
    ) -> Result<R, StepError<E>> {
        let recorded = self.perform(Operation::Effect { name: name.to_owned() }, async |call, Reservation { key, unknown, receipt: saved }| {
            let supplier = |source| StepError::Supplier { key, receipt: saved.clone(), source };
            let earlier = if unknown { lookup(key, saved.as_deref()).await.map_err(supplier)? } else { EffectOutcome::Absent };
            let outcome = match earlier {
                EffectOutcome::Absent => {
                    call.ask(Action::Prepare).await?;
                    dispatch(key).await.map_err(supplier)?
                }
                EffectOutcome::Applied { .. } | EffectOutcome::Unknown { .. } => earlier,
            };
            let (result, received) = match outcome {
                EffectOutcome::Applied { result, receipt } => (Some(to_raw_value(&result)), receipt),
                EffectOutcome::Unknown { receipt } => (None, receipt),
                EffectOutcome::Absent => return Err(JobsError::ExternalAbsent { key }.into()),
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
            Ok(call.guard().read(answer)?)
        };
        let performed = performing.await;
        call.end(performed)
    }

    pub(crate) fn call(&mut self) -> OpenCall<'_> {
        let request = self.guard.requests.fetch_add(1, Ordering::Relaxed);
        OpenCall { steps: self, request }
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
pub struct Cancellation {
    revocation: watch::Receiver<Option<Revocation>>,
    stopping: CancellationToken,
}

impl Cancellation {
    #[must_use]
    pub fn reason(&self) -> Option<CancellationReason> {
        let revoked = (*self.revocation.borrow()).map(|revocation| revocation.reason);
        let ended = || self.revocation.is_closed().then_some(CancellationReason::Lost);
        revoked.or_else(ended).or_else(|| self.stopping.is_cancelled().then_some(CancellationReason::Shutdown))
    }

    pub async fn cancelled(&self) -> CancellationReason {
        tokio::select! {
            biased;
            revocation = Revocation::first(self.revocation.clone()) => revocation.reason,
            () = self.stopping.cancelled() => CancellationReason::Shutdown,
        }
    }
}

// --- [LEASES]

#[derive(Debug)]
pub(crate) struct LeaseGuard {
    pub(crate) envelope: Envelope,
    pub(crate) link: Arc<Link>,
    revocation: watch::Receiver<Option<Revocation>>,
    is_observed: AtomicBool,
    is_completed: AtomicBool,
    requests: AtomicU32,
}

impl LeaseGuard {
    pub(crate) fn observe(&self) -> watch::Receiver<Option<Revocation>> {
        self.is_observed.store(true, Ordering::Relaxed);
        self.revocation.clone()
    }

    async fn over(&self) -> Revocation {
        let first = Revocation::first(self.revocation.clone()).await;
        if self.is_observed.load(Ordering::Relaxed) {
            let mut revocation = self.revocation.clone();
            let is_over = |latest: &Option<Revocation>| latest.is_some_and(|revocation| revocation.until <= Instant::now());
            tokio::select! {
                Ok(_) = revocation.wait_for(is_over) => {}
                () = sleep_until(first.until) => {}
            }
        }
        (*self.revocation.borrow()).unwrap_or(first)
    }

    fn complete(&self, outcome: Outcome) -> impl Future<Output = Result<Settlement, JobsError>> + Send + use<> {
        let completing = (!self.is_completed.swap(true, Ordering::Relaxed)).then(|| {
            let (reply, answer) = oneshot::channel();
            self.tell(Call::Complete { outcome, reply });
            self.answer(answer)
        });
        OptionFuture::from(completing).map(|settled| match settled {
            None | Some(Ok(())) => Ok(Settlement::Recorded),
            Some(Err(Pause::Suspended)) => Ok(Settlement::Suspended),
            Some(Err(Pause::Failed(error))) => Err(error),
        })
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn mark_completed(&self) { self.is_completed.store(true, Ordering::Relaxed); }

    // --- [CALLS]

    pub(crate) fn ask(&self, request: u32, action: Action) -> impl Future<Output = Result<Answer, Pause>> + Send + use<> {
        let (reply, answer) = oneshot::channel();
        self.tell(Call::Ask { request, action, reply });
        self.answer(answer)
    }

    pub(crate) fn end(&self, request: u32, failure: Option<Failure>) { self.tell(Call::End { request, failure }); }

    fn tell(&self, call: Call) { self.link.tell(self.envelope.lease.delivery, call); }

    fn answer<T: Send>(&self, answer: oneshot::Receiver<Result<T, Pause>>) -> impl Future<Output = Result<T, Pause>> + Send + use<T> {
        let (link, lease, revocation) = (Arc::clone(&self.link), self.envelope.lease, self.revocation.clone());
        async move {
            match answer.await {
                Ok(answered) => answered,
                Err(_dropped) if revocation.borrow().is_some_and(|latest| latest.reason == CancellationReason::Suspended) => Err(Pause::Suspended),
                Err(_dropped) if link.inputs.is_closed() => Err(link.stopped.clone().await.err().unwrap_or_else(|| lease.lost()).into()),
                Err(_dropped) => Err(lease.lost().into()),
            }
        }
    }

    fn read<R: DeserializeOwned>(&self, answer: Answer) -> Result<R, JobsError> {
        match answer {
            Answer::Recorded(result) => Ok(serde_path_to_error::deserialize(result.as_ref())?),
            Answer::Opened(_) => Err(self.envelope.lease.lost()),
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) { self.tell(Call::Abandon); }
}

#[derive(Debug)]
pub(crate) struct OpenCall<'steps> {
    steps: &'steps mut Steps,
    request: u32,
}

impl OpenCall<'_> {
    pub(crate) fn guard(&self) -> &LeaseGuard { &self.steps.guard }

    pub(crate) async fn ask(&self, action: Action) -> Result<Answer, JobsError> {
        self.guard().ask(self.request, action).await.map_err(|pause| match pause {
            Pause::Failed(error) => error,
            Pause::Suspended => self.guard().envelope.lease.lost(),
        })
    }

    pub(crate) fn steps(&self) -> Steps { Steps { guard: Arc::clone(&self.steps.guard), within: Some(self.request), .. } }

    pub(crate) fn end<T, E>(self, result: Result<T, E>) -> Result<T, E>
    where Failure: for<'error> From<&'error E> {
        let call = ManuallyDrop::new(self);
        call.guard().end(call.request, result.as_ref().err().map(Failure::from));
        result
    }
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) { self.guard().end(self.request, Some(Failure::default())); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    message.map_or_else(|| "panicked".to_owned(), |message| format!("panicked: {message}"))
}
