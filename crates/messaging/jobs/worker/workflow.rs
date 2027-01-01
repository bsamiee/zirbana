use core::iter;
use core::ops::ControlFlow;
use std::collections::BTreeMap;

use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Command, Reply};
use crate::errors::{ErrorCode, JobsError};
use crate::job::{CancellationReason, Lease};
use crate::operation::{Action, Answer, Failure, Operation, Reservation};
use crate::store::StepRequest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Workflow {
    lease: Lease,
    operations: BTreeMap<u32, OpenOperation> = BTreeMap::new(),
    failures: BTreeMap<Option<Uuid>, JobsError> = BTreeMap::new(),
    occurrences: BTreeMap<(Option<Uuid>, String), u32> = BTreeMap::new(),
    pub(super) has_diverged: bool = false,
}

impl Workflow {
    pub(super) const fn new(lease: Lease) -> Self { Self { lease, .. } }

    // --- [CALLS]

    pub(super) fn ask(&mut self, request: u32, action: Action, ending: Option<CancellationReason>, reply: Reply<Answer>) {
        let opened = match action {
            Action::Open { within, branch, operation } => self.open(request, within, &branch, operation),
            Action::Record { result, receipt } => self.close(request, result, receipt),
            Action::Prepare => self.prepare(request, ending),
            Action::Read => self.close(request, None, None),
        };
        match opened {
            Ok(open) if matches!(open.progress, Progress::Opening | Progress::Closing) => open.reply = Some(reply),
            Ok(open) => drop(reply.send(Ok(Answer::Opened(Reservation { key: open.step.id, .. })))),
            Err(refusal) => drop(reply.send(Err(refusal))),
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

    fn open(&mut self, request: u32, within: Option<u32>, branch: &str, operation: Operation) -> Result<&mut OpenOperation, JobsError> {
        let parent = self.admit(request, within, &operation)?;
        let name = format!("{branch}{operation}");
        let number = *self.occurrences.entry((parent, name.clone())).and_modify(|count| *count += 1).or_insert(1);
        let id = Uuid::new_v5(&parent.unwrap_or(self.lease.id), format!("{number}:{name}").as_bytes());
        let progress = if operation == Operation::Completion { Progress::Prepared } else { Progress::Opening };
        let step = StepRequest { lease: self.lease, id, parent, operation, result: None, receipt: None };
        Ok(self.operations.entry(request).or_insert(OpenOperation { step, progress, .. }))
    }

    fn admit(&self, request: u32, within: Option<u32>, operation: &Operation) -> Result<Option<Uuid>, JobsError> {
        (!self.operations.contains_key(&request)).ok_or(JobsError::InvalidStep { request })?;
        let is_running = |outer: &u32| self.operations.get(outer).filter(|open| open.progress == Progress::Running).ok_or(JobsError::InvalidStep { request: *outer });
        let completing = || self.operations.values().find(|open| open.step.operation == Operation::Completion);
        match (within.as_ref().map(is_running).transpose()?.or_else(completing).map(|outer| &outer.step), operation) {
            (None, Operation::Completion) => self.unfinished(None).map_or(Ok(None), Err),
            (None, Operation::Step { .. } | Operation::Effect { .. } | Operation::Sleep { .. } | Operation::Wait { .. }) => Ok(None),
            (Some(StepRequest { id, operation: Operation::Step { .. }, .. }), Operation::Step { .. } | Operation::Effect { .. }) => Ok(Some(*id)),
            (Some(outer), _) => Err(JobsError::MisplacedOperation { operation: operation.clone(), within: outer.operation.clone() }),
        }
    }

    fn prepare(&mut self, request: u32, ending: Option<CancellationReason>) -> Result<&mut OpenOperation, JobsError> {
        let unfinished = self.operations.get(&request).and_then(|open| self.unfinished(Some(open.step.id)));
        let open = self.operations.get_mut(&request).filter(|open| open.progress == Progress::Running).ok_or(JobsError::InvalidStep { request })?;
        open.progress = match (&open.step.operation, ending) {
            (Operation::Step { .. }, _) => unfinished.map_or(Ok(Progress::Prepared), Err),
            (Operation::Effect { .. }, None) => Ok(Progress::Running),
            (Operation::Effect { .. }, Some(reason)) => Err(JobsError::Undispatched { key: open.step.id, reason }),
            (Operation::Sleep { .. } | Operation::Wait { .. } | Operation::Completion, _) => Err(JobsError::InvalidStep { request }),
        }?;
        Ok(open)
    }

    fn close(&mut self, request: u32, result: Option<Box<RawValue>>, receipt: Option<String>) -> Result<&mut OpenOperation, JobsError> {
        let is_due = |open: &&mut OpenOperation| {
            matches!(
                (open.progress, &open.step.operation, &result, &receipt),
                (Progress::Running, Operation::Effect { .. }, ..) | (Progress::Running, Operation::Step { .. }, Some(_), None) | (Progress::Prepared, _, None, None)
            )
        };
        let open = self.operations.get_mut(&request).filter(is_due).ok_or(JobsError::InvalidStep { request })?;
        (open.progress, open.step.result, open.step.receipt) = (Progress::Closing, result, receipt);
        Ok(open)
    }

    fn fail(&mut self, request: u32, Failure { reason, code }: Failure) {
        self.has_diverged |= code == Some(ErrorCode::NonDeterministic);
        if let Some(open) = self.operations.get(&request) {
            self.failures.entry(open.step.parent).or_insert_with(|| open.unfinished(reason));
        }
    }

    // --- [RECORDS]

    pub(super) fn recording(&self) -> usize { self.operations.values().filter(|open| open.progress == Progress::Recording).count() }

    pub(super) fn turns(&mut self) -> impl Iterator<Item = Command> {
        let turns = iter::from_fn(|| {
            let (request, turn) = self.operations.iter().find_map(|(&request, open)| self.turn(request, open).map(|turn| (request, turn)))?;
            if let Err(refusal) = turn {
                self.recorded(request, Err(refusal));
                return Some(None);
            }
            let open = self.operations.get_mut(&request)?;
            open.progress = Progress::Recording;
            Some(Some(Command::Record { request, step: open.step.clone() }))
        });
        turns.flatten()
    }

    pub(super) fn recorded(&mut self, request: u32, answer: Result<Answer, JobsError>) {
        let Some(open) = self.operations.get_mut(&request) else { return };
        let reply = open.reply.take();
        match (&answer, &reply) {
            (Ok(Answer::Opened(_)), Some(_)) => open.progress = Progress::Running,
            (Ok(Answer::Recorded(_)), Some(_)) => open.progress = Progress::Answered,
            (answer, _) => {
                self.fail(request, answer.as_ref().err().map_or_default(Failure::from));
                self.operations.remove(&request);
            }
        }
        drop(reply.map(|reply| reply.send(answer)));
    }

    fn turn(&self, request: u32, open: &OpenOperation) -> Option<Result<(), JobsError>> {
        let is_suspended_by = |ahead: &OpenOperation| ahead.step.parent == open.step.parent && (ahead.step.operation.suspends() || open.step.operation.suspends());
        let (scope, is_waiting) = match open.progress {
            Progress::Opening => (open.step.parent, self.operations.range(..request).any(|(_, ahead)| is_suspended_by(ahead))),
            Progress::Closing => (Some(open.step.id), self.operations.values().any(|child| child.step.parent == Some(open.step.id))),
            Progress::Running | Progress::Prepared | Progress::Recording | Progress::Answered => return None,
        };
        self.failures.get(&scope).cloned().map(Err).or_else(|| (!is_waiting).then_some(Ok(())))
    }

    pub(super) fn unfinished(&self, scope: Option<Uuid>) -> Option<JobsError> {
        let open = || self.operations.values().find(|open| open.step.parent == scope).map(|open| open.unfinished(None));
        self.failures.get(&scope).cloned().or_else(open)
    }
}

#[derive(Debug)]
struct OpenOperation {
    step: StepRequest,
    progress: Progress,
    reply: Option<Reply<Answer>> = None,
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
