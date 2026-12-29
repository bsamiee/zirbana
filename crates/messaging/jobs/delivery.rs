use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::{future::pending, time::Duration};
use std::sync::Arc;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use crate::errors::{JobsError, StepError};
use crate::job::{CancellationReason, Envelope, Outcome};
use crate::schedule::PositiveDuration;
use crate::worker::Link;
use crate::worker::attempt::{Call, Cancellation};
use crate::worker::workflow::{Action, Answer, Failure, Operation, Reservation};

// --- [VALUES] --------------------------------------------------------------------------

tokio::task_local! { static CURRENT_STEP: (Uuid, u32); }

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTCOMES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome<R> {
    Applied { result: R, receipt: Option<String> },
    Absent,
    Unknown { receipt: Option<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalResult {
    Signal(Box<RawValue>),
    Timeout,
}

// --- [DELIVERIES]

#[derive(Debug)]
pub struct Delivery {
    pub(crate) envelope: Envelope,
    pub(crate) cancellation: watch::Receiver<Option<Cancellation>>,
    pub(crate) link: Arc<Link>,
    is_cooperative: AtomicBool,
    requests: AtomicU32,
}

impl Delivery {
    pub(crate) fn new(envelope: Envelope, cancellation: watch::Receiver<Option<Cancellation>>, link: Arc<Link>) -> Self {
        Self { envelope, cancellation, link, is_cooperative: AtomicBool::default(), requests: AtomicU32::new(1) }
    }

    #[must_use]
    pub const fn envelope(&self) -> &Envelope { &self.envelope }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> Uuid {
        let id = self.envelope.lease.id.hyphenated();
        Uuid::from_bytes(Md5::new().chain_update(id.encode_lower(&mut Uuid::encode_buffer()).as_bytes()).chain_update(b"/key:").chain_update(name).finalize().into())
    }

    pub fn complete(self, outcome: Outcome) -> impl Future<Output = Result<(), JobsError>> + Send {
        let (reply, answer) = oneshot::channel();
        self.link.tell(self.envelope.lease.delivery, Call::Complete { outcome, reply });
        Arc::clone(&self.link).answer(self.envelope.lease, answer)
    }

    // --- [CANCELLATION]

    pub async fn cancelled(&self) -> CancellationReason {
        self.is_cooperative.store(true, Ordering::Relaxed);
        tokio::select! {
            biased;
            cancellation = self.cancellation() => cancellation.reason,
            () = self.link.stopping.cancelled() => CancellationReason::Shutdown,
        }
    }

    #[cfg(feature = "bindings")]
    pub(crate) fn cancellations(&self) -> watch::Receiver<Option<Cancellation>> {
        self.is_cooperative.store(true, Ordering::Relaxed);
        self.cancellation.clone()
    }

    async fn cancellation(&self) -> Cancellation {
        let mut cancellation = self.cancellation.clone();
        let latest = cancellation.wait_for(Option::is_some).await.ok().and_then(|latest| *latest);
        latest.unwrap_or_else(|| Cancellation { reason: CancellationReason::Lost, until: Some(Instant::now()) })
    }

    pub(crate) async fn expired(&self) {
        let Some(until) = self.cancellation().await.until else { return pending().await };
        if self.is_cooperative.load(Ordering::Relaxed) {
            let mut latest = self.cancellation.clone();
            let is_over = |latest: &Option<Cancellation>| latest.and_then(|cancellation| cancellation.until).is_some_and(|ended| ended <= Instant::now());
            tokio::select! {
                _ = latest.wait_for(is_over) => {}
                () = sleep_until(until) => {}
            }
        }
    }

    // --- [STEPS]

    pub async fn step<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce() -> Result<R, E>) -> Result<R, StepError<E>> {
        let call = self.call();
        let recorded = call.perform(Operation::Step { name: name.to_owned() }, async |_| {
            let result = to_raw_value(&effect().await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
            Ok(call.ask(Action::Record { result: Some(result), receipt: None }).await?)
        });
        recorded.await
    }

    pub async fn step_external<R: Serialize + DeserializeOwned, E>(
        &self,
        name: &str,
        lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<EffectOutcome<R>, E>,
        dispatch: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<R>, E>,
    ) -> Result<R, StepError<E>> {
        let call = self.call();
        let recorded = call.perform(Operation::Effect { name: name.to_owned() }, async |Reservation { key, unknown, receipt: saved }| {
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
                Ok(answer @ (Answer::Recorded(_) | Answer::Suspended)) => return Ok(answer),
                Err(error) => (received.or(saved), Some(error)),
            };
            Err(JobsError::ExternalUnknown { key, receipt, source: source.map(Arc::new) }.into())
        });
        recorded.await
    }

    // --- [SUSPENSION]

    pub async fn sleep(&self, duration: Duration) -> Result<bool, JobsError> { self.suspend(Operation::Sleep { duration }).await.map(Option::unwrap_or_default) }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> { self.suspend(Operation::Wait { name: name.to_owned(), timeout: timeout.get() }).await }

    async fn suspend<R: DeserializeOwned>(&self, operation: Operation) -> Result<Option<R>, JobsError> {
        let call = self.call();
        call.end(match call.open(operation).await {
            Ok(Answer::Suspended) => Ok(None),
            answered => answered.and_then(|answer| self.read(answer)).map(Some),
        })
    }

    // --- [CALLS]

    pub(crate) fn call(&self) -> OpenCall<'_> { OpenCall { delivery: self, request: self.requests.fetch_add(1, Ordering::Relaxed) } }

    pub(crate) fn ask(&self, request: u32, action: Action) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> {
        let (reply, answer) = oneshot::channel();
        self.link.tell(self.envelope.lease.delivery, Call::Ask { request, action, reply });
        Arc::clone(&self.link).answer(self.envelope.lease, answer)
    }

    pub(crate) fn end(&self, request: u32, failure: Option<Failure>) { self.link.tell(self.envelope.lease.delivery, Call::End { request, failure }); }

    fn read<R: DeserializeOwned>(&self, answer: Answer) -> Result<R, JobsError> {
        match answer {
            Answer::Recorded(result) => Ok(serde_path_to_error::deserialize(result.as_ref())?),
            Answer::Opened(_) | Answer::Suspended => Err(self.envelope.lease.lost()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct OpenCall<'delivery> {
    delivery: &'delivery Delivery,
    request: u32,
}

impl OpenCall<'_> {
    pub(crate) fn ask(&self, action: Action) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> { self.delivery.ask(self.request, action) }

    pub(crate) fn open(&self, operation: Operation) -> impl Future<Output = Result<Answer, JobsError>> + Send + use<> {
        let delivery = self.delivery.envelope.lease.delivery;
        let within = CURRENT_STEP.try_get().ok().and_then(|(outer, request)| (outer == delivery).then_some(request));
        self.ask(Action::Open { within, operation })
    }

    pub(crate) async fn perform<R: DeserializeOwned, E>(&self, operation: Operation, effect: impl AsyncFnOnce(Reservation) -> Result<Answer, StepError<E>>) -> Result<R, StepError<E>> {
        let performing = async {
            let answer = match self.open(operation).await? {
                Answer::Opened(reservation) => CURRENT_STEP.scope((self.delivery.envelope.lease.delivery, self.request), effect(reservation)).await?,
                answer @ (Answer::Recorded(_) | Answer::Suspended) => answer,
            };
            Ok(self.delivery.read(answer)?)
        };
        self.end(performing.await)
    }

    pub(crate) fn end<T, E>(&self, result: Result<T, E>) -> Result<T, E>
    where Failure: for<'error> From<&'error E> {
        self.delivery.end(self.request, result.as_ref().err().map(Failure::from));
        result
    }
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) { self.delivery.end(self.request, Some(Failure::default())); }
}
