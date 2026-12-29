use core::task::Poll;
use core::{iter, mem, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_with::As;
use uuid::Uuid;

use super::attempt::Reply;
use super::state_machine::Command;
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{CancellationReason, Lease, Outcome};
use crate::schedule::{NonnegativeDuration, truncate_interval};
use crate::store::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Operation {
    #[display("step {name}")]
    Step { name: String },
    #[display("step {name}")]
    Effect { name: String },
    #[display("sleep")]
    Sleep {
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[cfg_attr(feature = "bindings", schemars(with = "String"))]
        duration: Duration,
    },
    #[display("wait {name}")]
    Wait {
        name: String,
        #[serde(deserialize_with = "As::<NonnegativeDuration>::deserialize")]
        #[cfg_attr(feature = "bindings", schemars(with = "String"))]
        timeout: Duration,
    },
    #[display("completion")]
    Completion,
}

impl Operation {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Step { name } | Self::Effect { name } | Self::Wait { name, .. } => name,
            Self::Sleep { .. } => "sleep",
            Self::Completion => "completion",
        }
    }

    #[must_use]
    pub const fn suspends(&self) -> bool { matches!(self, Self::Sleep { .. } | Self::Wait { .. }) }

    pub(crate) fn delay(&self) -> Option<Duration> {
        match self {
            Self::Sleep { duration } | Self::Wait { timeout: duration, .. } => Some(truncate_interval(*duration)),
            Self::Step { .. } | Self::Effect { .. } | Self::Completion => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Action {
    Open {
        within: Option<u32>,
        operation: Operation,
    },
    Record {
        #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
        result: Option<Box<RawValue>>,
        receipt: Option<String>,
    },
    Prepare,
    Read,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Opened(Reservation),
    Recorded(Box<RawValue>),
    #[serde(skip)]
    Suspended,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
pub struct Reservation {
    pub key: Uuid,
    pub unknown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

impl Reservation {
    const fn new(key: Uuid) -> Self { Self { key, unknown: false, receipt: None } }
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "bindings", derive(Deserialize, schemars::JsonSchema), serde(default, deny_unknown_fields))]
pub struct Failure {
    pub reason: Option<String>,
    #[cfg_attr(feature = "bindings", serde(deserialize_with = "ErrorCode::deserialize_state"), schemars(with = "Option<String>"))]
    pub code: Option<ErrorCode>,
}

impl From<&JobsError> for Failure {
    fn from(error: &JobsError) -> Self { Self { reason: Some(error.to_string()), code: error.code() } }
}

impl<E> From<&StepError<E>> for Failure {
    fn from(error: &StepError<E>) -> Self {
        match error {
            StepError::Worker(error) => Self::from(error),
            StepError::Handler(_) | StepError::Supplier { .. } => Self::default(),
        }
    }
}

// --- [RUNS]

#[derive(Debug)]
pub(super) struct Workflow {
    lease: Lease,
    operations: BTreeMap<u32, OpenOperation> = BTreeMap::new(),
    failures: BTreeMap<Option<u32>, JobsError> = BTreeMap::new(),
    occurrences: BTreeMap<(Option<u32>, String), NonZero<u32>> = BTreeMap::new(),
    conclusion: Option<Conclusion> = None,
}

#[derive(Debug)]
struct OpenOperation {
    id: Uuid,
    within: Option<u32>,
    parent: Option<Uuid>,
    operation: Operation,
    progress: Progress,
    reply: Option<Reply<Answer>> = None,
}

#[derive(Debug)]
enum Progress {
    Opening,
    Running,
    Prepared,
    Closing { result: Option<Box<RawValue>>, receipt: Option<String> },
    Recording,
    Answered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conclusion {
    Committed,
    Diverged,
}

impl OpenOperation {
    const fn accepts(&self, has_result: bool, has_receipt: bool) -> bool {
        match (&self.progress, &self.operation) {
            (Progress::Running, Operation::Step { .. }) => has_result && !has_receipt,
            (Progress::Running, Operation::Effect { .. }) => true,
            (Progress::Prepared, _) => !has_result && !has_receipt,
            (Progress::Running, Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion)
            | (Progress::Opening | Progress::Closing { .. } | Progress::Recording | Progress::Answered, _) => false,
        }
    }

    fn unfinished(&self, reason: Option<String>) -> JobsError { JobsError::UnfinishedStep { step: self.operation.name().to_owned(), reason } }
}

impl Workflow {
    pub(super) const fn new(lease: Lease) -> Self { Self { lease, .. } }

    // --- [CALLS]

    pub(super) fn ask(&mut self, request: u32, action: Action, ending: Option<CancellationReason>, reply: Reply<Answer>) -> Vec<Command> {
        let answer = match action {
            Action::Open { within, operation } => self.open(request, within, operation),
            Action::Record { result, receipt } => self.close(request, result, receipt),
            Action::Prepare => self.prepare(request, ending),
            Action::Read => self.close(request, None, None),
        };
        match answer.transpose() {
            Some(answer) => vec![Command::Answer(reply, answer)],
            None => {
                self.operations.entry(request).and_modify(|open| open.reply = Some(reply));
                self.turns().collect()
            }
        }
    }

    fn open(&mut self, request: u32, within: Option<u32>, operation: Operation) -> Result<Option<Answer>, JobsError> {
        let parent = self.admit(request, within, &operation)?;
        let number = *self.occurrences.entry((within, operation.to_string())).and_modify(|count| *count = count.saturating_add(1)).or_insert(NonZero::<u32>::MIN);
        let id = Uuid::new_v5(&parent.unwrap_or(self.lease.id), format!("{number}:{operation}").as_bytes());
        let (progress, answer) = match operation {
            Operation::Completion => (Progress::Prepared, Some(Answer::Opened(Reservation::new(id)))),
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. } => (Progress::Opening, None),
        };
        self.operations.insert(request, OpenOperation { id, within, parent, operation, progress, .. });
        Ok(answer)
    }

    fn admit(&self, request: u32, within: Option<u32>, operation: &Operation) -> Result<Option<Uuid>, JobsError> {
        let is_completing = self.conclusion == Some(Conclusion::Committed) || self.operations.values().any(|open| open.operation == Operation::Completion);
        (!is_completing).ok_or(JobsError::UnsupportedOperation { operation: "take another operation once a delivery completes" })?;
        (!self.operations.contains_key(&request)).ok_or(JobsError::InvalidStep { request })?;
        match (within, operation) {
            (Some(outer), operation) => self.enclosing(outer, operation).map(Some),
            (None, Operation::Completion) => self.finished(None).map(|()| None),
            (None, Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. }) => Ok(None),
        }
    }

    fn enclosing(&self, request: u32, operation: &Operation) -> Result<Uuid, JobsError> {
        let outer = self.operations.get(&request).filter(|open| matches!(open.progress, Progress::Running)).ok_or(JobsError::InvalidStep { request })?;
        match (&outer.operation, operation) {
            (Operation::Step { .. }, Operation::Step { .. } | Operation::Effect { .. }) => Ok(outer.id),
            (Operation::Step { name }, Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion) => Err(JobsError::PauseInStep { step: name.clone(), operation: operation.clone() }),
            (Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion, _) =>
                Err(JobsError::UnsupportedOperation { operation: "start a workflow step in a supplier callback" }),
        }
    }

    fn prepare(&mut self, request: u32, ending: Option<CancellationReason>) -> Result<Option<Answer>, JobsError> {
        let children = self.finished(Some(request));
        let open = self.operations.get_mut(&request).filter(|open| matches!(open.progress, Progress::Running)).ok_or(JobsError::InvalidStep { request })?;
        open.progress = match (&open.operation, ending) {
            (Operation::Step { .. }, _) => children.map(|()| Progress::Prepared),
            (Operation::Effect { .. }, None) => Ok(Progress::Running),
            (Operation::Effect { .. }, Some(reason)) => Err(JobsError::Undispatched { key: open.id, reason }),
            (Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion, _) => Err(JobsError::InvalidStep { request }),
        }?;
        Ok(Some(Answer::Opened(Reservation::new(open.id))))
    }

    fn close(&mut self, request: u32, result: Option<Box<RawValue>>, receipt: Option<String>) -> Result<Option<Answer>, JobsError> {
        let open = self.operations.get_mut(&request).filter(|open| open.accepts(result.is_some(), receipt.is_some()));
        open.ok_or(JobsError::InvalidStep { request })?.progress = Progress::Closing { result, receipt };
        Ok(None)
    }

    pub(super) fn end(&mut self, request: u32, failure: Option<Failure>) {
        let is_divergent = failure.as_ref().is_some_and(|failure| failure.code == Some(ErrorCode::NonDeterministic));
        self.conclusion = self.conclusion.or(is_divergent.then_some(Conclusion::Diverged));
        let Some(open) = self.operations.remove(&request) else { return };
        match (failure, &open.progress, &open.operation) {
            (None, Progress::Prepared | Progress::Answered, Operation::Completion) => self.conclusion = Some(Conclusion::Committed),
            (None, Progress::Answered, _) => {}
            (failure, ..) => _ = self.failures.entry(open.within).or_insert_with(|| open.unfinished(failure.and_then(|failure| failure.reason))),
        }
    }

    // --- [RECORDS]

    pub(super) fn turns(&mut self) -> impl Iterator<Item = Command> {
        iter::from_fn(|| {
            let (request, turn) = self.operations.iter().find_map(|(&request, open)| match self.turn(request, open) {
                Poll::Ready(turn) => Some((request, turn)),
                Poll::Pending => None,
            })?;
            match turn {
                Ok(()) => self.record(request),
                Err(refusal) => self.refuse(request, refusal),
            }
        })
    }

    fn turn(&self, request: u32, open: &OpenOperation) -> Poll<Result<(), JobsError>> {
        let is_suspended_by = |ahead: &OpenOperation| ahead.within == open.within && (ahead.operation.suspends() || open.operation.suspends());
        let (scope, is_waiting) = match open.progress {
            Progress::Opening => (open.within, self.operations.range(..request).any(|(_, ahead)| is_suspended_by(ahead))),
            Progress::Closing { .. } => (Some(request), self.operations.values().any(|child| child.within == Some(request))),
            Progress::Running | Progress::Prepared | Progress::Recording | Progress::Answered => return Poll::Pending,
        };
        match (self.failures.get(&scope), is_waiting) {
            (Some(failure), _) => Poll::Ready(Err(failure.clone())),
            (None, true) => Poll::Pending,
            (None, false) => Poll::Ready(Ok(())),
        }
    }

    fn record(&mut self, request: u32) -> Option<Command> {
        let open = self.operations.get_mut(&request)?;
        let (result, receipt) = match mem::replace(&mut open.progress, Progress::Recording) {
            Progress::Closing { result, receipt } => (result, receipt),
            Progress::Opening | Progress::Running | Progress::Prepared | Progress::Recording | Progress::Answered => (None, None),
        };
        Some(Command::Record { request, step: StepRequest { lease: self.lease, id: open.id, parent: open.parent, operation: open.operation.clone(), result, receipt } })
    }

    pub(super) fn recorded(&mut self, request: u32, answer: Result<Answer, JobsError>) -> Option<Command> {
        match answer {
            Ok(answer) => {
                let open = self.operations.get_mut(&request)?;
                open.progress = match &answer {
                    Answer::Opened(_) => Progress::Running,
                    Answer::Recorded(_) | Answer::Suspended => Progress::Answered,
                };
                Some(Command::Answer(open.reply.take()?, Ok(answer)))
            }
            Err(refusal) => self.refuse(request, refusal),
        }
    }

    fn refuse(&mut self, request: u32, refusal: JobsError) -> Option<Command> {
        let reply = self.operations.get_mut(&request).and_then(|open| open.reply.take());
        self.end(request, Some(Failure::from(&refusal)));
        Some(Command::Answer(reply?, Err(refusal)))
    }

    // --- [CONCLUSION]

    fn finished(&self, within: Option<u32>) -> Result<(), JobsError> {
        let unfinished = || self.operations.values().find(|open| open.within == within).map(|open| open.unfinished(None));
        self.failures.get(&within).cloned().or_else(unfinished).map_or(Ok(()), Err)
    }

    pub(super) fn conclude(&self, outcome: Outcome) -> Option<(Outcome, Result<(), JobsError>)> {
        match (self.conclusion, outcome, self.finished(None)) {
            (Some(Conclusion::Committed), ..) => None,
            (Some(Conclusion::Diverged), ..) => Some((Outcome::Diverged, Ok(()))),
            (None, Outcome::Completed, Err(unfinished)) => Some((Outcome::Retry { delay: None, reason: Some(unfinished.to_string()) }, Err(unfinished))),
            (None, outcome, _) => Some((outcome, Ok(()))),
        }
    }
}
