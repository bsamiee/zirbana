use core::ops::ControlFlow;
use core::task::Poll;
use core::{iter, mem, num::NonZero};
use std::collections::BTreeMap;

use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Command, Reply};
use crate::errors::{ErrorCode, Failure, JobsError, Pause};
use crate::job::{CancellationReason, Lease, Outcome};
use crate::operation::{Action, Answer, Operation, Reservation};
use crate::store::StepRequest;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const AFTER_COMPLETION: JobsError = JobsError::UnsupportedOperation { operation: "take another operation once a delivery completes" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Workflow {
    lease: Lease,
    operations: BTreeMap<u32, OpenOperation> = BTreeMap::new(),
    failures: BTreeMap<Option<u32>, JobsError> = BTreeMap::new(),
    occurrences: BTreeMap<(Option<u32>, String), NonZero<u32>> = BTreeMap::new(),
    has_diverged: bool = false,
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

impl OpenOperation {
    const fn is_recording(&self) -> bool { matches!(self.progress, Progress::Recording) }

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
            Action::Open { within, branch, operation } => self.open(request, within, &branch, operation),
            Action::Record { result, receipt } => self.close(request, result, receipt),
            Action::Prepare => self.prepare(request, ending),
            Action::Read => self.close(request, None, None),
        };
        match answer.transpose() {
            Some(answer) => vec![Command::Answer(reply, answer.map_err(Pause::Failed))],
            None => {
                self.operations.entry(request).and_modify(|open| open.reply = Some(reply));
                self.turns().collect()
            }
        }
    }

    fn open(&mut self, request: u32, within: Option<u32>, branch: &str, operation: Operation) -> Result<Option<Answer>, JobsError> {
        let parent = self.admit(request, within, &operation)?;
        let name = format!("{branch}{operation}");
        let number = *self.occurrences.entry((within, name.clone())).and_modify(|count| *count = count.saturating_add(1)).or_insert(NonZero::<u32>::MIN);
        let id = Uuid::new_v5(&parent.unwrap_or(self.lease.id), format!("{number}:{name}").as_bytes());
        let (progress, answer) = match operation {
            Operation::Completion => (Progress::Prepared, Some(Answer::Opened(Reservation::new(id)))),
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. } => (Progress::Opening, None),
        };
        self.operations.insert(request, OpenOperation { id, within, parent, operation, progress, .. });
        Ok(answer)
    }

    fn admit(&self, request: u32, within: Option<u32>, operation: &Operation) -> Result<Option<Uuid>, JobsError> {
        let is_completing = self.operations.values().any(|open| open.operation == Operation::Completion);
        (!is_completing).ok_or(AFTER_COMPLETION)?;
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

    pub(super) fn end(&mut self, request: u32, failure: Option<Failure>) -> ControlFlow<()> {
        let Some(open) = self.operations.get_mut(&request) else { return ControlFlow::Continue(()) };
        let is_recording = open.is_recording();
        let ended = match (failure, &open.progress, &open.operation) {
            (None, Progress::Prepared | Progress::Answered, Operation::Completion) => ControlFlow::Break(()),
            (None, Progress::Answered, _) => ControlFlow::Continue(()),
            (failure, ..) => {
                open.reply = None;
                self.fail(request, failure.unwrap_or_default());
                ControlFlow::Continue(())
            }
        };
        (!is_recording).then(|| self.operations.remove(&request));
        ended
    }

    fn fail(&mut self, request: u32, Failure { reason, code }: Failure) {
        self.has_diverged |= code == Some(ErrorCode::NonDeterministic);
        let failure = self.operations.get(&request).map(|open| (open.within, open.unfinished(reason)));
        failure.into_iter().for_each(|(within, unfinished)| _ = self.failures.entry(within).or_insert(unfinished));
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
                Err(refusal) => self.recorded(request, Err(refusal)),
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
                Some(Command::Answer(reply?, Err(Pause::Failed(refusal?))))
            }
        }
    }

    pub(super) fn is_recording(&self) -> bool { self.operations.values().any(OpenOperation::is_recording) }

    pub(super) fn suspend(&mut self, request: u32) {
        let reply = self.operations.get_mut(&request).and_then(|open| open.reply.take());
        reply.into_iter().for_each(|reply| drop(reply.send(Err(Pause::Suspended))));
    }

    // --- [CONCLUSION]

    fn finished(&self, within: Option<u32>) -> Result<(), JobsError> {
        let unfinished = || self.operations.values().find(|open| open.within == within).map(|open| open.unfinished(None));
        self.failures.get(&within).cloned().or_else(unfinished).map_or(Ok(()), Err)
    }

    pub(super) fn abandon(&self) -> Outcome {
        let reason = self.finished(None).map_or_else(|unfinished| unfinished.to_string(), |()| "the handler ended without an outcome".to_owned());
        self.conclude(Outcome::Retry { delay: None, reason: Some(reason) }).0
    }

    pub(super) fn conclude(&self, outcome: Outcome) -> (Outcome, Option<JobsError>) {
        match (self.has_diverged, outcome, self.finished(None)) {
            (true, ..) => (Outcome::Diverged, None),
            (false, Outcome::Completed, Err(unfinished)) => (Outcome::Retry { delay: None, reason: Some(unfinished.to_string()) }, Some(unfinished)),
            (false, outcome, _) => (outcome, None),
        }
    }
}
