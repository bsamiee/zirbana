use core::iter;
use core::mem::{self, DropGuard};
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::{RawValue, to_raw_value};
use serde_with::As;
use tokio::sync::watch;
use uuid::Uuid;

use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{CancellationReason, Envelope, Lease, Outcome};
use crate::schedule::{NonnegativeDuration, PositiveDuration};
use crate::worker::Worker;
use crate::worker::state_machine::{Command, Reply};

// --- [VALUES] --------------------------------------------------------------------------

tokio::task_local! { static CURRENT_STEP: (Uuid, u32); }

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) enum Settlement {
    #[default]
    Open,
    Suspended,
    #[cfg(feature = "postgres")]
    Transaction(Outcome),
}

#[derive(Debug)]
pub struct Delivery<'worker> {
    pub(crate) worker: &'worker Worker,
    pub(crate) envelope: Envelope,
    pub(crate) cancelled: watch::Receiver<Option<CancellationReason>>,
    pub(crate) settlement: Mutex<Settlement>,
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
        self.run_step(name, false, async |ask, _, _| {
            let result = to_raw_value(&effect().await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
            self.ask(Ask { result: Some(result), ..ask }).await.map_err(StepError::from)
        })
        .await
    }

    pub async fn step_external<R: Serialize + DeserializeOwned, E>(
        &self,
        name: &str,
        lookup: impl for<'receipt> AsyncFnOnce(Uuid, Option<&'receipt str>) -> Result<EffectOutcome<R>, E>,
        dispatch: impl AsyncFnOnce(Uuid) -> Result<EffectOutcome<R>, E>,
    ) -> Result<R, StepError<E>> {
        self.run_step(name, true, async |ask, _, opened| {
            let effect = opened.ok_or_else(|| self.envelope.lease.lost())?;
            let key = effect.key;
            let supplier = |source| StepError::Supplier { key, receipt: effect.receipt.clone(), source };
            let found = if effect.unknown { lookup(key, effect.receipt.as_deref()).await.map_err(supplier)? } else { EffectOutcome::Absent };
            let outcome = match found {
                EffectOutcome::Absent if self.cancelled.borrow().is_some() || self.worker.stopping.is_cancelled() => return Err(self.envelope.lease.lost().into()),
                EffectOutcome::Absent => dispatch(key).await.map_err(supplier)?,
                known => known,
            };
            let (encoded, received) = match outcome {
                EffectOutcome::Applied { result, receipt } => (to_raw_value(&result).map(Some), receipt),
                EffectOutcome::Unknown { receipt } => (Ok(None), receipt),
                EffectOutcome::Absent => return Err(JobsError::ExternalAbsent { key }.into()),
            };
            let changed = received.is_some() && received != effect.receipt;
            let uncertain = |source: Option<JobsError>| JobsError::ExternalUnknown { key, receipt: received.clone().or_else(|| effect.receipt.clone()), source: source.map(Arc::new) };
            let (result, cause) = match encoded {
                Ok(result) => (result, None),
                Err(cause) => (None, Some(JobsError::from(cause))),
            };
            if result.is_some() || changed {
                let answer = self.ask(Ask { result, receipt: received.clone(), ..ask }).await.map_err(|error| uncertain(Some(error)))?;
                if matches!(answer, Answer::Recorded(_)) {
                    return Ok(answer);
                }
            }
            Err(uncertain(cause).into())
        })
        .await
    }

    pub(crate) async fn run_step<R: DeserializeOwned, E>(
        &self,
        name: &str,
        external: bool,
        perform: impl AsyncFnOnce(Ask, Uuid, Option<OpenEffect>) -> Result<Answer, StepError<E>>,
    ) -> Result<R, StepError<E>> {
        let lease = &self.envelope.lease;
        let ask = Ask { external, ..self.worker.operation(lease, OperationKind::Step, name, None) };
        let performing = self.worker.cancel_unfinished_step_on_drop(lease, ask.request);
        let answer = match self.ask(ask.clone()).await? {
            Answer::Opened { step, effect } => CURRENT_STEP.scope((lease.delivery, ask.request), perform(ask, step, effect)).await?,
            recorded => recorded,
        };
        let result = answer.recorded().ok_or_else(|| lease.lost())?;
        DropGuard::dismiss(performing);
        Ok(serde_path_to_error::deserialize(result.as_ref()).map_err(JobsError::from)?)
    }

    pub(crate) fn ask(&self, ask: Ask) -> impl Future<Output = Result<Answer, JobsError>> { self.worker.call((self.envelope.lease.id, ask.delivery), Call::Ask(ask, None)) }

    pub async fn sleep(&self, duration: Duration) -> Result<bool, JobsError> {
        let woke = self.worker.sleep(&self.envelope.lease, duration).await?;
        if !woke {
            *self.settlement.lock() = Settlement::Suspended;
        }
        Ok(woke)
    }

    pub async fn wait(&self, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let received = self.worker.wait(&self.envelope.lease, name, timeout).await?;
        if received.is_none() {
            *self.settlement.lock() = Settlement::Suspended;
        }
        Ok(received)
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
    pub(crate) id: Uuid,
    pub(crate) operation: Operation,
    pub(crate) parent: Option<Uuid>,
    pub(crate) result: Option<Box<RawValue>>,
    pub(crate) delay: Option<Duration>,
    pub(crate) external: bool,
    pub(crate) receipt: Option<String>,
}

impl StepRequest {
    pub(crate) fn identify(lease: &Lease, within: Option<Uuid>, operation: &Operation, number: NonZero<u32>) -> Uuid {
        Uuid::new_v5(&within.unwrap_or(lease.id), format!("{number}:{operation}").as_bytes())
    }

    pub(crate) fn answer(&self, result: Option<Box<RawValue>>, unknown: bool, receipt: Option<String>) -> Answer {
        match (result, self.operation.kind) {
            (Some(result), _) => Answer::Recorded(result),
            (None, OperationKind::Step) => Answer::Opened { step: self.id, effect: self.external.then_some(OpenEffect { key: self.id, unknown, receipt }) },
            (None, OperationKind::Wait | OperationKind::Sleep) => Answer::Settled,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome<R> {
    Applied { result: R, receipt: Option<String> },
    Absent,
    Unknown { receipt: Option<String> },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct OpenEffect {
    pub key: Uuid,
    pub unknown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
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
    #[serde(default)]
    pub external: bool,
    pub receipt: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Answer {
    Recorded(Box<RawValue>),
    Opened { step: Uuid, effect: Option<OpenEffect> },
    Ready,
    Settled,
}

impl Answer {
    pub(crate) fn recorded(self) -> Option<Box<RawValue>> {
        match self {
            Self::Recorded(result) => Some(result),
            Self::Opened { .. } | Self::Ready | Self::Settled => None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct AttemptSteps {
    pending: Vec<OpenStep>,
    issued: BTreeSet<u32>,
    occurrences: BTreeMap<(Option<u32>, Operation), NonZero<u32>>,
    pub(crate) completing: bool,
    pub(crate) diverged: bool,
}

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
    Recording,
    Running,
    Committing,
    Completed(Reply),
    Failed(Option<String>),
}

impl OpenStep {
    const fn is_failed(&self) -> bool { matches!(self.progress, StepProgress::Failed(_)) }

    fn is_suspension(&self) -> bool { self.step.operation.kind != OperationKind::Step }

    fn unfinished_error(&self) -> JobsError {
        let reason = match &self.progress {
            StepProgress::Failed(reason) => reason.clone(),
            _ => None,
        };
        JobsError::UnfinishedStep { step: self.step.operation.name.clone(), reason }
    }
}

impl AttemptSteps {
    pub(crate) fn request(&mut self, lease: Lease, Ask { request, within, operation, delay, result, external, receipt, .. }: Ask, stated: Option<NonZero<u32>>, reply: Reply) -> Option<Command> {
        let invalid = |channel| Some(Command::Answer(channel, Err(JobsError::InvalidStep { request })));
        let explicit = stated.map(|number| StepRequest::identify(&lease, None, &operation, number));
        if let Some(open) = self.pending.iter_mut().find(|open| explicit.map_or(open.request == request, |id| open.step.id == id)) {
            let can_record = match open.progress {
                StepProgress::Running => stated.is_some() || result.is_some() || receipt.is_some(),
                StepProgress::Committing => result.is_none(),
                _ => false,
            };
            if !can_record || open.within != within || open.step.operation != operation || open.step.external != external || delay.is_some() || !external && receipt.is_some() {
                return invalid(reply);
            }
            (open.step.result, open.step.receipt, open.progress) = (result, receipt, StepProgress::Completed(reply));
            return None;
        }
        let suspension = operation.kind != OperationKind::Step;
        if self.completing || suspension != delay.is_some() || suspension && external || receipt.is_some() || stated.is_none() && (result.is_some() || !self.issued.insert(request)) {
            return invalid(reply);
        }
        let parent = match within {
            None => None,
            Some(parent_request) => {
                let Some(outer) = self.pending.iter().find(|open| open.request == parent_request && matches!(open.progress, StepProgress::Running)) else {
                    return invalid(reply);
                };
                if outer.step.external {
                    let error = JobsError::UnsupportedOperation { operation: "start a workflow step in a supplier callback" };
                    return Some(Command::Answer(reply, Err(error)));
                }
                if suspension {
                    let error = JobsError::PauseInStep { step: outer.step.operation.name.clone(), kind: operation.kind };
                    return Some(Command::Answer(reply, Err(error)));
                }
                Some(outer.step.id)
            }
        };
        let id = explicit.unwrap_or_else(|| {
            let number = self.occurrences.entry((within, operation.clone())).and_modify(|count| *count = count.saturating_add(1)).or_insert(NonZero::<u32>::MIN);
            StepRequest::identify(&lease, parent, &operation, *number)
        });
        let step = StepRequest { lease, id, operation, parent, result, delay, external, receipt };
        self.pending.push(OpenStep { request, within, step, progress: StepProgress::Requested(reply) });
        None
    }

    pub(crate) fn check(&mut self, within: Option<u32>) -> Result<Answer, JobsError> {
        if let Some(error) = self.unfinished(within) {
            return Err(error);
        }
        match within {
            Some(request) => {
                let step = self.pending.iter_mut().find(|open| open.request == request && !open.step.external && matches!(open.progress, StepProgress::Running));
                step.ok_or(JobsError::InvalidStep { request })?.progress = StepProgress::Committing;
            }
            None if self.completing => return Err(JobsError::UnsupportedOperation { operation: "complete the same delivery twice" }),
            None => self.completing = true,
        }
        Ok(Answer::Ready)
    }

    pub(crate) fn fail(&mut self, request: u32, reason: Option<String>) {
        let Some(step) = self.pending.iter_mut().find(|open| open.request == request && !open.is_failed()) else { return };
        step.progress = StepProgress::Failed(reason);
    }

    pub(crate) fn record(&mut self, id: Uuid, recorded: &Result<Answer, JobsError>) -> impl Iterator<Item = Command> {
        self.diverged |= recorded.as_ref().is_err_and(|failure| failure.code() == Some(ErrorCode::NonDeterministic));
        self.pending.retain_mut(|open| {
            if open.step.id != id || open.is_failed() {
                return true;
            }
            open.progress = match recorded {
                Ok(Answer::Opened { .. }) => StepProgress::Running,
                Ok(_) => return false,
                Err(failure) => StepProgress::Failed(Some(failure.to_string())),
            };
            true
        });
        self.advance()
    }

    pub(crate) fn unfinished(&self, within: Option<u32>) -> Option<JobsError> { self.blocking_step(within, usize::MAX, true).map(OpenStep::unfinished_error) }

    pub(crate) fn advance(&mut self) -> impl Iterator<Item = Command> {
        iter::from_fn(move || {
            let (index, ready) = self.pending.iter().enumerate().find_map(|(index, open)| Some((index, self.readiness(index, open)?)))?;
            let open = self.pending.get_mut(index)?;
            let (StepProgress::Requested(reply) | StepProgress::Completed(reply)) = mem::replace(&mut open.progress, StepProgress::Recording) else { return None };
            Some(match ready {
                Ok(()) => Command::RecordStep(StepRequest { result: open.step.result.take(), receipt: open.step.receipt.take(), ..open.step.clone() }, reply),
                Err(refusal) => {
                    open.progress = StepProgress::Failed(None);
                    Command::Answer(reply, Err(refusal))
                }
            })
        })
    }

    fn readiness(&self, index: usize, open: &OpenStep) -> Option<Result<(), JobsError>> {
        let blocked_by = match open.progress {
            StepProgress::Requested(_) => self.blocking_step(open.within, index, open.is_suspension()),
            StepProgress::Completed(_) => self.blocking_step(Some(open.request), usize::MAX, true),
            _ => return None,
        };
        blocked_by.map_or(Some(Ok(())), |other| other.is_failed().then(|| Err(other.unfinished_error())))
    }

    fn blocking_step(&self, within: Option<u32>, before: usize, wait_for_all: bool) -> Option<&OpenStep> {
        let siblings = self.pending.iter().take(before).filter(|open| open.within == within);
        siblings.filter(|open| wait_for_all || open.is_suspension() || open.is_failed()).min_by_key(|open| !open.is_failed())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub async fn step(&self, lease: &Lease, name: &str, number: NonZero<u32>, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        let ask = Ask { delivery: lease.delivery, request: self.next_request_id(), within: None, operation, delay: None, result, external: false, receipt: None };
        self.call((lease.id, lease.delivery), Call::Ask(ask, Some(number))).await.map(Answer::recorded)
    }

    pub async fn sleep(&self, lease: &Lease, duration: Duration) -> Result<bool, JobsError> {
        self.suspend(lease, OperationKind::Sleep, "sleep", duration).await.map(|answer| answer.recorded().is_some())
    }

    pub async fn wait(&self, lease: &Lease, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> {
        let received = self.suspend(lease, OperationKind::Wait, name, timeout.get()).await?.recorded();
        Ok(received.map(|text| serde_path_to_error::deserialize(text.as_ref())).transpose()?)
    }

    fn operation(&self, lease: &Lease, kind: OperationKind, name: &str, delay: Option<Duration>) -> Ask {
        let within = CURRENT_STEP.try_get().ok().and_then(|(delivery, outer)| (delivery == lease.delivery).then_some(outer));
        Ask { delivery: lease.delivery, request: self.next_request_id(), within, operation: Operation { kind, name: name.to_owned() }, delay, result: None, external: false, receipt: None }
    }

    async fn suspend(&self, lease: &Lease, kind: OperationKind, name: &str, duration: Duration) -> Result<Answer, JobsError> {
        let ask = self.operation(lease, kind, name, Some(duration));
        let asking = self.cancel_unfinished_step_on_drop(lease, ask.request);
        let answer = self.call((lease.id, lease.delivery), Call::Ask(ask, None)).await?;
        DropGuard::dismiss(asking);
        Ok(answer)
    }

    fn cancel_unfinished_step_on_drop(&self, lease: &Lease, request: u32) -> DropGuard<u32, impl FnOnce(u32)> {
        let delivery = (lease.id, lease.delivery);
        DropGuard::new(request, move |request| drop(self.call(delivery, Call::Fail { request, reason: None })))
    }
}
