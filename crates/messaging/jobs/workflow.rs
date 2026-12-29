use core::iter;
use core::mem::{self, DropGuard};
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::OptionFuture;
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

// --- [DELIVERIES]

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
    pub fn idempotency_key(&self, name: &str) -> Uuid {
        let id = self.envelope.lease.id.hyphenated();
        Uuid::from_bytes(Md5::new().chain_update(id.encode_lower(&mut Uuid::encode_buffer()).as_bytes()).chain_update(b"/key:").chain_update(name).finalize().into())
    }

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
            let recover = effect.unknown.then(|| lookup(key, effect.receipt.as_deref()));
            let found = OptionFuture::from(recover).await.transpose().map_err(supplier)?;
            let outcome = match found.unwrap_or(EffectOutcome::Absent) {
                EffectOutcome::Absent if self.cancelled.borrow().is_some() || self.worker.stopping.is_cancelled() => return Err(self.envelope.lease.lost().into()),
                EffectOutcome::Absent => dispatch(key).await.map_err(supplier)?,
                known => known,
            };
            let (encoded, received) = match outcome {
                EffectOutcome::Applied { result, receipt } => (to_raw_value(&result).map(Some), receipt),
                EffectOutcome::Unknown { receipt } => (Ok(None), receipt),
                EffectOutcome::Absent => return Err(JobsError::ExternalAbsent { key }.into()),
            };
            let receipt = received.filter(|receipt| Some(receipt) != effect.receipt.as_ref());
            let (result, cause) = match encoded {
                Ok(result) => (result, None),
                Err(cause) => (None, Some(JobsError::from(cause))),
            };
            let record = (result.is_some() || receipt.is_some()).then(|| self.ask(Ask { result, receipt: receipt.clone(), ..ask }));
            let source = match OptionFuture::from(record).await {
                Some(Ok(answer @ Answer::Recorded(_))) => return Ok(answer),
                Some(Err(error)) => Some(error),
                Some(Ok(Answer::Opened { .. } | Answer::Ready | Answer::Settled)) | None => cause,
            };
            Err(JobsError::ExternalUnknown { key, receipt: receipt.or(effect.receipt), source: source.map(Arc::new) }.into())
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
        let request = ask.request;
        let answer = async {
            match self.ask(ask.clone()).await? {
                Answer::Opened { step, effect } => CURRENT_STEP.scope((lease.delivery, request), perform(ask, step, effect)).await,
                recorded => Ok(recorded),
            }
        };
        self.worker.read(lease, request, answer).await?.ok_or_else(|| lease.lost().into())
    }

    pub(crate) fn ask(&self, ask: Ask) -> impl Future<Output = Result<Answer, JobsError>> { self.worker.call((self.envelope.lease.id, ask.delivery), Question::Ask(ask, RequestMode::Typed)) }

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

// --- [WORKFLOW_RECORDS]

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
pub(crate) enum RequestMode {
    Numbered(NonZero<u32>),
    Typed,
}

#[derive(Debug)]
pub(crate) enum Call {
    Query(Question, Reply),
    Decoded(u32),
    Fail { request: u32, reason: Option<String> },
}

#[derive(Debug)]
pub(crate) enum Question {
    Ask(Ask, RequestMode),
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

// --- [ATTEMPTS]

#[derive(Debug, Default)]
pub(crate) struct AttemptSteps {
    pending: Vec<OpenStep>,
    issued: BTreeSet<u32>,
    failures: BTreeMap<Option<u32>, JobsError>,
    occurrences: BTreeMap<(Option<u32>, Operation), NonZero<u32>>,
    pub(crate) completing: bool,
    pub(crate) diverged: bool,
}

#[derive(Debug)]
struct OpenStep {
    request: u32,
    within: Option<u32>,
    mode: RequestMode,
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
    Decoding,
}

impl AttemptSteps {
    pub(crate) fn request(&mut self, lease: Lease, Ask { request, within, operation, delay, result, external, receipt, .. }: Ask, mode: RequestMode, reply: Reply) -> Option<Command> {
        let invalid = |channel| Some(Command::Answer(channel, Err(JobsError::InvalidStep { request })));
        let explicit = match mode {
            RequestMode::Numbered(number) => Some(StepRequest::identify(&lease, None, &operation, number)),
            RequestMode::Typed => None,
        };
        if let Some(open) = self.pending.iter_mut().find(|open| explicit.map_or(open.request == request, |id| open.step.id == id)) {
            let can_record = match open.progress {
                StepProgress::Running => explicit.is_some() || result.is_some() || receipt.is_some(),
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
        if self.completing || suspension != delay.is_some() || suspension && external || receipt.is_some() || explicit.is_none() && (result.is_some() || !self.issued.insert(request)) {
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
        self.pending.push(OpenStep { request, within, mode, step, progress: StepProgress::Requested(reply) });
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
        let Some(open) = self.pending.extract_if(.., |open| open.request == request).next() else { return };
        self.failures.entry(open.within).or_insert(JobsError::UnfinishedStep { step: open.step.operation.name, reason });
    }

    pub(crate) fn decoded(&mut self, request: u32) { self.pending.retain(|open| open.request != request || !matches!(open.progress, StepProgress::Decoding)); }

    pub(crate) fn record(&mut self, id: Uuid, recorded: &Result<Answer, JobsError>) -> impl Iterator<Item = Command> {
        self.diverged |= recorded.as_ref().is_err_and(|failure| failure.code() == Some(ErrorCode::NonDeterministic));
        if let Some((index, open)) = self.pending.iter_mut().enumerate().find(|(_, open)| open.step.id == id) {
            match (recorded, &open.mode) {
                (Ok(Answer::Opened { .. }), _) => open.progress = StepProgress::Running,
                (Ok(Answer::Recorded(_)), RequestMode::Typed) => open.progress = StepProgress::Decoding,
                (Ok(Answer::Recorded(_)), RequestMode::Numbered(_)) | (Ok(Answer::Ready | Answer::Settled), _) => drop(self.pending.try_remove(index)),
                (Err(failure), _) => {
                    let request = open.request;
                    self.fail(request, Some(failure.to_string()));
                }
            }
        }
        self.advance()
    }

    pub(crate) fn unfinished(&self, within: Option<u32>) -> Option<JobsError> {
        self.failures.get(&within).cloned().or_else(|| {
            let open = self.pending.iter().find(|open| open.within == within)?;
            Some(JobsError::UnfinishedStep { step: open.step.operation.name.clone(), reason: None })
        })
    }

    pub(crate) fn advance(&mut self) -> impl Iterator<Item = Command> {
        iter::from_fn(move || {
            let (index, ready) = self.pending.iter().enumerate().find_map(|(index, open)| Some((index, self.readiness(index, open)?)))?;
            let open = self.pending.get_mut(index)?;
            let (StepProgress::Requested(reply) | StepProgress::Completed(reply)) = mem::replace(&mut open.progress, StepProgress::Recording) else { return None };
            Some(match ready {
                Ok(()) => Command::RecordStep(StepRequest { result: open.step.result.take(), receipt: open.step.receipt.take(), ..open.step.clone() }, reply),
                Err(refusal) => {
                    let request = open.request;
                    self.fail(request, None);
                    Command::Answer(reply, Err(refusal))
                }
            })
        })
    }

    fn readiness(&self, index: usize, open: &OpenStep) -> Option<Result<(), JobsError>> {
        let (within, before, wait_for_all) = match open.progress {
            StepProgress::Requested(_) => (open.within, index, open.step.operation.kind != OperationKind::Step),
            StepProgress::Completed(_) => (Some(open.request), usize::MAX, true),
            _ => return None,
        };
        match self.failures.get(&within) {
            Some(failure) => Some(Err(failure.clone())),
            None => self.pending.iter().take(before).all(|other| other.within != within || !wait_for_all && other.step.operation.kind == OperationKind::Step).then_some(Ok(())),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worker {
    pub async fn step(&self, lease: &Lease, name: &str, number: NonZero<u32>, result: Option<Box<RawValue>>) -> Result<Option<Box<RawValue>>, JobsError> {
        let operation = Operation { kind: OperationKind::Step, name: name.to_owned() };
        let ask = Ask { delivery: lease.delivery, request: self.next_request_id(), within: None, operation, delay: None, result, external: false, receipt: None };
        self.call((lease.id, lease.delivery), Question::Ask(ask, RequestMode::Numbered(number))).await.map(Answer::recorded)
    }

    pub async fn sleep(&self, lease: &Lease, duration: Duration) -> Result<bool, JobsError> { self.suspend(lease, OperationKind::Sleep, "sleep", duration).await.map(Option::unwrap_or_default) }

    pub async fn wait(&self, lease: &Lease, name: &str, timeout: PositiveDuration) -> Result<Option<SignalResult>, JobsError> { self.suspend(lease, OperationKind::Wait, name, timeout.get()).await }

    fn operation(&self, lease: &Lease, kind: OperationKind, name: &str, delay: Option<Duration>) -> Ask {
        let within = CURRENT_STEP.try_get().ok().and_then(|(delivery, outer)| (delivery == lease.delivery).then_some(outer));
        Ask { delivery: lease.delivery, request: self.next_request_id(), within, operation: Operation { kind, name: name.to_owned() }, delay, result: None, external: false, receipt: None }
    }

    async fn suspend<R: DeserializeOwned>(&self, lease: &Lease, kind: OperationKind, name: &str, duration: Duration) -> Result<Option<R>, JobsError> {
        let ask = self.operation(lease, kind, name, Some(duration));
        self.read(lease, ask.request, self.call((lease.id, lease.delivery), Question::Ask(ask, RequestMode::Typed))).await
    }

    async fn read<R: DeserializeOwned, E: From<JobsError>>(&self, lease: &Lease, request: u32, answer: impl Future<Output = Result<Answer, E>>) -> Result<Option<R>, E> {
        let delivery = (lease.id, lease.delivery);
        let asking = DropGuard::new(request, |request| self.tell(delivery, Call::Fail { request, reason: None }));
        match answer.await? {
            Answer::Recorded(result) => {
                let value = serde_path_to_error::deserialize(result.as_ref()).map_err(JobsError::from)?;
                self.tell(delivery, Call::Decoded(DropGuard::dismiss(asking)));
                Ok(Some(value))
            }
            Answer::Settled => {
                DropGuard::dismiss(asking);
                Ok(None)
            }
            Answer::Ready | Answer::Opened { .. } => Err(lease.lost().into()),
        }
    }
}
