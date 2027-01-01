use core::iter;
use core::ops::ControlFlow;
use core::task::Poll;
use std::collections::BTreeMap;

use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Command, Reply};
use crate::errors::{ErrorCode, JobsError};
use crate::job::{CancellationReason, Lease, Outcome};
use crate::operation::{Action, Answer, Failure, Operation, Reservation};
use crate::store::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Workflow {
    lease: Lease,
    operations: BTreeMap<u32, OpenOperation> = BTreeMap::new(),
    failures: BTreeMap<Option<u32>, JobsError> = BTreeMap::new(),
    occurrences: BTreeMap<(Option<u32>, String), u32> = BTreeMap::new(),
    has_diverged: bool = false,
}

impl Workflow {
    pub(super) const fn new(lease: Lease) -> Self { Self { lease, .. } }

    // --- [CALLS]

    pub(super) fn ask(&mut self, request: u32, action: Action, ending: Option<CancellationReason>, reply: Reply) -> Option<Command> {
        let answer = match action {
            Action::Open { within, branch, operation } => self.open(request, within, &branch, operation),
            Action::Record { result, receipt } => self.close(request, result, receipt),
            Action::Prepare => self.prepare(request, ending),
            Action::Read => self.close(request, None, None),
        };
        match answer.transpose() {
            Some(answer) => Some(Command::Answer(reply, answer)),
            None => {
                self.operations.entry(request).and_modify(|open| open.reply = Some(reply));
                None
            }
        }
    }

    pub(super) fn end(&mut self, request: u32, failure: Option<Failure>) -> ControlFlow<()> {
        let Some(open) = self.operations.get_mut(&request) else { return ControlFlow::Continue(()) };
        let progress = open.progress;
        let ended = match (failure, progress, &open.step.operation) {
            (None, Progress::Prepared | Progress::Answered, Operation::Completion) => ControlFlow::Break(()),
            (None, Progress::Answered, _) => ControlFlow::Continue(()),
            (failure, ..) => {
                open.reply = None;
                self.fail(request, failure.unwrap_or_default());
                ControlFlow::Continue(())
            }
        };
        (progress != Progress::Recording).then(|| self.operations.remove(&request));
        ended
    }

    fn open(&mut self, request: u32, within: Option<u32>, branch: &str, operation: Operation) -> Result<Option<Answer>, JobsError> {
        let parent = self.admit(request, within, &operation)?;
        let name = format!("{branch}{operation}");
        let number = *self.occurrences.entry((within, name.clone())).and_modify(|count| *count += 1).or_insert(1);
        let id = Uuid::new_v5(&parent.unwrap_or(self.lease.id), format!("{number}:{name}").as_bytes());
        let (progress, answer) = match operation {
            Operation::Completion => (Progress::Prepared, Some(Answer::Opened(Reservation { key: id, .. }))),
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. } => (Progress::Opening, None),
        };
        let step = StepRequest { lease: self.lease, id, parent, operation, result: None, receipt: None };
        self.operations.insert(request, OpenOperation { within, step, progress, .. });
        Ok(answer)
    }

    fn admit(&self, request: u32, within: Option<u32>, operation: &Operation) -> Result<Option<Uuid>, JobsError> {
        (!self.operations.contains_key(&request)).ok_or(JobsError::InvalidStep { request })?;
        let is_running = |outer: &u32| self.operations.get(outer).filter(|open| open.progress == Progress::Running).ok_or(JobsError::InvalidStep { request: *outer });
        let completing = || self.operations.values().find(|open| open.step.operation == Operation::Completion);
        match (within.as_ref().map(is_running).transpose()?.or_else(completing).map(|outer| &outer.step), operation) {
            (None, Operation::Completion) => self.finished(None).map(|()| None),
            (None, Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. }) => Ok(None),
            (Some(StepRequest { id, operation: Operation::Step { .. }, .. }), Operation::Step { .. } | Operation::Effect { .. }) => Ok(Some(*id)),
            (Some(outer), _) => Err(JobsError::MisplacedOperation { operation: operation.clone(), within: outer.operation.clone() }),
        }
    }

    fn prepare(&mut self, request: u32, ending: Option<CancellationReason>) -> Result<Option<Answer>, JobsError> {
        let children = self.finished(Some(request));
        let open = self.operations.get_mut(&request).filter(|open| open.progress == Progress::Running).ok_or(JobsError::InvalidStep { request })?;
        open.progress = match (&open.step.operation, ending) {
            (Operation::Step { .. }, _) => children.map(|()| Progress::Prepared),
            (Operation::Effect { .. }, None) => Ok(Progress::Running),
            (Operation::Effect { .. }, Some(reason)) => Err(JobsError::Undispatched { key: open.step.id, reason }),
            (Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion, _) => Err(JobsError::InvalidStep { request }),
        }?;
        Ok(Some(Answer::Opened(Reservation { key: open.step.id, .. })))
    }

    fn close(&mut self, request: u32, result: Option<Box<RawValue>>, receipt: Option<String>) -> Result<Option<Answer>, JobsError> {
        let is_due = |open: &&mut OpenOperation| {
            matches!(
                (open.progress, &open.step.operation, &result, &receipt),
                (Progress::Running, Operation::Effect { .. }, ..) | (Progress::Running, Operation::Step { .. }, Some(_), None) | (Progress::Prepared, _, None, None)
            )
        };
        let open = self.operations.get_mut(&request).filter(is_due).ok_or(JobsError::InvalidStep { request })?;
        (open.progress, open.step.result, open.step.receipt) = (Progress::Closing, result, receipt);
        Ok(None)
    }

    fn fail(&mut self, request: u32, Failure { reason, code }: Failure) {
        self.has_diverged |= code == Some(ErrorCode::NonDeterministic);
        if let Some(open) = self.operations.get(&request) {
            self.failures.entry(open.within).or_insert_with(|| open.unfinished(reason));
        }
    }

    // --- [RECORDS]

    pub(super) fn recording(&self) -> usize { self.operations.values().filter(|open| open.progress == Progress::Recording).count() }

    pub(super) fn turns(&mut self) -> impl Iterator<Item = Command> {
        iter::from_fn(|| {
            let (request, turn) = self.operations.iter().find_map(|(&request, open)| match self.turn(request, open) {
                Poll::Ready(turn) => Some((request, turn)),
                Poll::Pending => None,
            })?;
            match turn {
                Ok(()) => self.record(request),
                Err(refusal) => self.recorded(request, Err(refusal)),
            }
        })
    }

    pub(super) fn recorded(&mut self, request: u32, answer: Result<Answer, JobsError>) -> Option<Command> {
        let open = self.operations.get_mut(&request)?;
        match (answer, open.reply.take()) {
            (Ok(answer), Some(reply)) => {
                open.progress = match &answer {
                    Answer::Opened(_) => Progress::Running,
                    Answer::Recorded(_) => Progress::Answered,
                };
                Some(Command::Answer(reply, Ok(answer)))
            }
            (answer, reply) => {
                let refusal = answer.err();
                self.fail(request, refusal.as_ref().map_or_default(Failure::from));
                self.operations.remove(&request);
                Some(Command::Answer(reply?, Err(refusal?)))
            }
        }
    }

    fn turn(&self, request: u32, open: &OpenOperation) -> Poll<Result<(), JobsError>> {
        let is_suspended_by = |ahead: &OpenOperation| ahead.within == open.within && (ahead.step.operation.suspends() || open.step.operation.suspends());
        let (scope, is_waiting) = match open.progress {
            Progress::Opening => (open.within, self.operations.range(..request).any(|(_, ahead)| is_suspended_by(ahead))),
            Progress::Closing => (Some(request), self.operations.values().any(|child| child.within == Some(request))),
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
        open.progress = Progress::Recording;
        let (result, receipt) = (open.step.result.take(), open.step.receipt.take());
        Some(Command::Record { request, step: StepRequest { result, receipt, ..open.step.clone() } })
    }

    // --- [CONCLUSION]

    pub(super) fn conclude(&self, outcome: Option<Outcome>, explanation: Option<String>) -> (Outcome, Result<Answer, JobsError>) {
        let (outcome, refusal) = match (self.has_diverged, outcome, self.finished(None)) {
            (true, ..) => (Outcome::Diverged, None),
            (false, None, finished) => {
                let left = || finished.map_or_else(|unfinished| unfinished.to_string(), |()| "the handler ended without an outcome".to_owned());
                (Outcome::Retry { delay: None, reason: Some(explanation.unwrap_or_else(left)) }, None)
            }
            (false, Some(Outcome::Completed), Err(unfinished)) => (Outcome::Retry { delay: None, reason: Some(unfinished.to_string()) }, Some(unfinished)),
            (false, Some(Outcome::Retry { delay, reason }), _) => (Outcome::Retry { delay, reason: reason.or(explanation) }, None),
            (false, Some(outcome @ (Outcome::Completed | Outcome::Failed { .. } | Outcome::Diverged)), _) => (outcome, None),
        };
        (outcome, refusal.map_or_else(|| Ok(Answer::null()), Err))
    }

    fn finished(&self, within: Option<u32>) -> Result<(), JobsError> {
        let unfinished = || self.operations.values().find(|open| open.within == within).map(|open| open.unfinished(None));
        self.failures.get(&within).cloned().or_else(unfinished).map_or(Ok(()), Err)
    }
}

#[derive(Debug)]
struct OpenOperation {
    within: Option<u32>,
    step: StepRequest,
    progress: Progress,
    reply: Option<Reply> = None,
}

impl OpenOperation {
    fn unfinished(&self, reason: Option<String>) -> JobsError { JobsError::UnfinishedStep { step: self.step.operation.name().to_owned(), reason } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Opening,
    Running,
    Prepared,
    Closing,
    Recording,
    Answered,
}
