use core::iter;
use core::mem::{self, DropGuard};
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::As;
use tokio::sync::watch;
use uuid::Uuid;

use crate::errors::{JobsError, StepError};
use crate::job::{CancellationReason, Envelope, Lease, Outcome};
use crate::schedule::{NonnegativeDuration, PositiveDuration};
use crate::worker::Worker;
use crate::worker::state_machine::{Command, Reply};

// --- [VALUES] --------------------------------------------------------------------------

tokio::task_local! { static CURRENT_STEP: (Uuid, u32); }

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Delivery<'worker> {
    pub(crate) worker: &'worker Worker,
    pub(crate) envelope: Envelope,
    pub(crate) cancelled: watch::Receiver<Option<CancellationReason>>,
    pub(crate) released: AtomicBool,
    pub(crate) cooperative: AtomicBool,
}

impl Delivery<'_> {
    #[must_use]
    pub const fn envelope(&self) -> &Envelope { &self.envelope }

    pub(crate) async fn cancellation_reason(&self) -> CancellationReason { self.cancelled.clone().wait_for(Option::is_some).await.ok().and_then(|reason| *reason).unwrap_or(CancellationReason::Lost) }

    pub async fn cancelled(&self) -> CancellationReason {
        self.cooperative.store(true, Ordering::Relaxed);
        tokio::select! {
            biased;
            reason = self.cancellation_reason() => reason,
            () = self.worker.stopping.cancelled() => CancellationReason::Shutdown,
        }
    }

    #[must_use]
    pub fn idempotency_key(&self, name: &str) -> Uuid { Uuid::from_bytes(Md5::digest(format!("{}/key:{name}", self.envelope.lease.id)).into()) }

    pub async fn step<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce() -> Result<R, E>) -> Result<R, StepError<E>> {
        self.run_step(name, async |request, _| {
            let result = effect().await.map_err(StepError::Handler)?;
            let text = to_raw_value(&result).map_err(JobsError::from)?;
            self.worker.ask(&self.envelope.lease, request, (OperationKind::Step, name), None, Some(text)).await?;
            Ok(result)
        })
        .await
    }

    pub(crate) async fn run_step<R: DeserializeOwned, E>(&self, name: &str, perform: impl AsyncFnOnce(u32, StepRequest) -> Result<R, StepError<E>>) -> Result<R, StepError<E>> {
        let (lease, request) = (&self.envelope.lease, self.worker.next_request_id());
        match self.worker.ask(lease, request, (OperationKind::Step, name), None, None).await? {
            Answer::Recorded(text) => Ok(serde_path_to_error::deserialize(text.as_ref()).map_err(JobsError::from)?),
            Answer::Unrecorded(step) => {
                let performing = self.worker.cancel_unfinished_step_on_drop(lease, request);
                let result = CURRENT_STEP.scope((lease.delivery, request), perform(request, step)).await?;
                DropGuard::dismiss(performing);
                Ok(result)
            }
            Answer::Settled => Err(lease.lost().into()),
        }
    }

    pub async fn sleep(&self, duration: Duration) -> Result<bool, JobsError> { self.worker.sleep(&self.envelope.lease, duration).await.inspect(|&woke| self.released.store(!woke, Ordering::Relaxed)) }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        self.worker.wait(&self.envelope.lease, name, timeout).await.inspect(|received| self.released.store(received.is_none(), Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[display("{kind} {name}")]
pub struct Operation {
    pub kind: OperationKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum OperationKind {
    Step,
    Sleep,
    Wait,
}

#[derive(Debug, Clone)]
pub(crate) struct StepRequest {
    pub(crate) lease: Lease,
    pub(crate) operation: Operation,
    pub(crate) number: NonZero<u32>,
    pub(crate) within: Option<String>,
    pub(crate) result: Option<Box<RawValue>>,
    pub(crate) delay: Option<Duration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalResult {
    Signal(Box<RawValue>),
    Timeout,
}

#[derive(Debug)]
pub(crate) enum Call {
    Ask(Ask, Option<NonZero<u32>>),
    Fail { request: u32, reason: Option<String> },
    Check { within: Option<u32> },
    Complete(Outcome),
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub delivery: Uuid,
    pub request: u32,
    pub within: Option<u32>,
    pub operation: Operation,
    #[serde(default, deserialize_with = "As::<Option<NonnegativeDuration>>::deserialize")]
    #[cfg_attr(feature = "bindings", schemars(with = "Option<String>"))]
    pub delay: Option<Duration>,
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    pub result: Option<Box<RawValue>>,
}

#[derive(Debug)]
pub(crate) enum Answer {
    Recorded(Box<RawValue>),
    Unrecorded(StepRequest),
    Settled,
}

impl Answer {
    fn recorded(self) -> Option<Box<RawValue>> {
        match self {
            Self::Recorded(result) => Some(result),
            Self::Unrecorded(_) | Self::Settled => None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct AttemptSteps(Vec<OpenStep>);

#[derive(Debug)]
struct OpenStep {
    request: u32,
    within: Option<u32>,
    step: StepRequest,
    progress: StepProgress,
}

#[derive(Debug)]
enum StepProgress {
    Requested(Reply),
    Running,
    Completed(Reply),
    Failed(Option<String>),
    Recorded,
}

impl OpenStep {
    const fn is_failed(&self) -> bool { matches!(self.progress, StepProgress::Failed(_)) }

    fn is_suspension(&self) -> bool { self.step.operation.kind != OperationKind::Step }

    fn unfinished_error(&self) -> JobsError {
        let reason = match &self.progress {
            StepProgress::Failed(reason) => reason.clone(),
            StepProgress::Requested(_) | StepProgress::Running | StepProgress::Completed(_) | StepProgress::Recorded => None,
        };
        JobsError::UnfinishedStep { step: self.step.operation.name.clone(), reason }
    }
}

impl AttemptSteps {
    pub(crate) fn request(&mut self, lease: Lease, Ask { request, within, operation, delay, result, .. }: Ask, stated: Option<NonZero<u32>>, reply: Reply) -> Option<Command> {
        let enclosing_step = match self.0.iter().find(|outer| within == Some(outer.request)) {
            Some(outer) if operation.kind != OperationKind::Step => {
                let error = JobsError::PauseInStep { step: outer.step.operation.name.clone(), kind: operation.kind };
                return Some(Command::Answer(reply, Err(error)));
            }
            outer => outer.map(|outer| outer.step.operation.name.clone()),
        };
        match self.0.iter_mut().find(|open| open.request == request && open.step.operation == operation) {
            Some(open) => (open.step.result, open.progress) = (result, StepProgress::Completed(reply)),
            None => {
                let earlier = self.0.iter().filter(|open| open.step.operation == operation);
                let number = stated.unwrap_or_else(|| earlier.fold(NonZero::<u32>::MIN, |number, _| number.saturating_add(1)));
                let step = StepRequest { lease, operation, number, within: enclosing_step, result, delay };
                self.0.push(OpenStep { request, within, step, progress: StepProgress::Requested(reply) });
            }
        }
        None
    }

    pub(crate) fn fail(&mut self, request: u32, reason: Option<String>) {
        let Some(step) = self.0.iter_mut().find(|open| open.request == request && !matches!(open.progress, StepProgress::Recorded)) else { return };
        step.progress = StepProgress::Failed(reason);
    }

    pub(crate) fn record(&mut self, step: &StepRequest) -> impl Iterator<Item = Command> {
        let open = self.0.iter_mut().find(|open| (&open.step.operation, open.step.number) == (&step.operation, step.number));
        open.into_iter().for_each(|open| open.progress = StepProgress::Recorded);
        self.advance()
    }

    pub(crate) fn unfinished(&self, within: Option<u32>) -> Option<JobsError> { self.blocking_step(within, usize::MAX, true).map(OpenStep::unfinished_error) }

    pub(crate) fn advance(&mut self) -> impl Iterator<Item = Command> {
        iter::from_fn(move || {
            let (index, ready) = self.0.iter().enumerate().find_map(|(index, open)| Some((index, self.readiness(index, open)?)))?;
            let open = self.0.get_mut(index)?;
            let (StepProgress::Requested(reply) | StepProgress::Completed(reply)) = mem::replace(&mut open.progress, StepProgress::Running) else { return None };
            Some(match ready {
                Ok(()) => Command::RecordStep(StepRequest { result: open.step.result.take(), ..open.step.clone() }, reply),
                Err(refusal) => Command::Answer(reply, Err(refusal)),
            })
        })
    }

    fn readiness(&self, index: usize, open: &OpenStep) -> Option<Result<(), JobsError>> {
        let blocked_by = match open.progress {
            StepProgress::Requested(_) => self.blocking_step(open.within, index, open.is_suspension()),
            StepProgress::Completed(_) => self.blocking_step(Some(open.request), usize::MAX, true),
            StepProgress::Running | StepProgress::Failed(_) | StepProgress::Recorded => return None,
        };
        blocked_by.map_or(Some(Ok(())), |other| other.is_failed().then(|| Err(other.unfinished_error())))
    }

    fn blocking_step(&self, within: Option<u32>, before: usize, wait_for_all: bool) -> Option<&OpenStep> {
        let siblings = self.0.iter().take(before).filter(|open| open.within == within && !matches!(open.progress, StepProgress::Recorded));
        siblings.filter(|open| wait_for_all || open.is_suspension() || open.is_failed()).min_by_key(|open| !open.is_failed())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub async fn step(&self, lease: &Lease, name: &str, number: NonZero<u32>, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        let ask = Ask { delivery: lease.delivery, request: number.get(), within: None, operation, delay: None, result };
        self.call((lease.id, lease.delivery), Call::Ask(ask, Some(number))).await.map(Answer::recorded)
    }

    pub async fn sleep(&self, lease: &Lease, duration: Duration) -> Result<bool, JobsError> {
        self.ask(lease, self.next_request_id(), (OperationKind::Sleep, "sleep"), Some(duration), None).await.map(|answer| answer.recorded().is_some())
    }

    pub async fn wait(&self, lease: &Lease, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let received = self.ask(lease, self.next_request_id(), (OperationKind::Wait, name), Some(timeout.get()), None).await?.recorded();
        Ok(received.map(|text| serde_path_to_error::deserialize(text.as_ref())).transpose()?)
    }

    pub(crate) async fn ask(&self, lease: &Lease, request: u32, (kind, name): (OperationKind, &str), delay: Option<Duration>, result: Option<Box<RawValue>>) -> Result<Answer, JobsError> {
        let asking = self.cancel_unfinished_step_on_drop(lease, request);
        let within = CURRENT_STEP.try_get().ok().and_then(|(delivery, outer)| (delivery == lease.delivery).then_some(outer));
        let ask = Ask { delivery: lease.delivery, request, within, operation: Operation { kind, name: name.to_owned() }, delay, result };
        let answer = self.call((lease.id, lease.delivery), Call::Ask(ask, None)).await?;
        DropGuard::dismiss(asking);
        Ok(answer)
    }

    fn cancel_unfinished_step_on_drop(&self, lease: &Lease, request: u32) -> DropGuard<u32, impl FnOnce(u32)> {
        let delivery = (lease.id, lease.delivery);
        DropGuard::new(request, move |request| drop(self.call(delivery, Call::Fail { request, reason: None })))
    }
}
