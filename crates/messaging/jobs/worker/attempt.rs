use core::{mem, ops::ControlFlow};

use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::WorkerConfig;
use super::state_machine::Command;
use super::workflow::{Action, Answer, Failure, Workflow};
use crate::errors::{ErrorCode, JobsError};
use crate::job::{CancellationReason, DeadLetterCause, Envelope, Lease, Outcome};
use crate::store::DeliveryChange;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

pub(crate) type Reply<T> = oneshot::Sender<Result<T, JobsError>>;

#[derive(Debug)]
pub(crate) enum Call {
    Ask { request: u32, action: Action, reply: Reply<Answer> },
    End { request: u32, failure: Option<Failure> },
    Complete { outcome: Outcome, reply: Reply<()> },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Cancellation {
    pub(crate) reason: CancellationReason,
    pub(crate) until: Option<Instant>,
}

// --- [ATTEMPTS]

#[derive(Debug)]
pub(super) struct Attempt {
    pub(super) lease: Lease,
    pub(super) next_update: Instant,
    is_streamed: bool,
    stage: Stage,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code))]
    refusals: u32 = 0,
}

#[derive(Debug)]
enum Stage {
    Unread(Envelope),
    Running { workflow: Workflow, cancellation: watch::Sender<Option<Cancellation>>, timeout: Option<Instant> },
    Settling { change: DeliveryChange, answer: Result<(), JobsError>, reply: Option<Reply<()>> },
}

impl Attempt {
    pub(super) fn new(envelope: Envelope, renewal: Instant, now: Instant, config: &WorkerConfig) -> Self {
        let (lease, is_streamed) = (envelope.lease, envelope.position.is_some());
        let checked = config.message.as_ref().map_or(Ok(()), |schema| schema.check(&envelope.payload));
        let (stage, next_update) = match checked {
            Ok(()) => (Stage::Unread(envelope), renewal),
            Err(mismatch) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %mismatch, "Payload does not match the schema of its message");
                let change = config.retry.retry(&lease, None, Some(mismatch.to_string()), DeadLetterCause::Invalid);
                (Stage::Settling { change, answer: Ok(()), reply: None }, now)
            }
        };
        Self { lease, next_update, is_streamed, stage, .. }
    }

    pub(super) const fn is_unread(&self) -> bool { matches!(self.stage, Stage::Unread(_)) }

    pub(super) const fn is_running(&self) -> bool { matches!(self.stage, Stage::Running { .. }) }

    pub(super) const fn is_awaited(&self) -> bool { matches!(self.stage, Stage::Settling { reply: Some(_), .. }) }

    // --- [HANDLER]

    pub(super) fn start(&mut self, now: Instant, config: &WorkerConfig) -> Option<(Envelope, watch::Receiver<Option<Cancellation>>)> {
        let (cancellation, cancelled) = watch::channel(None);
        let running = Stage::Running { workflow: Workflow::new(self.lease), cancellation, timeout: config.timeout.map(|limit| now + limit.get()) };
        match mem::replace(&mut self.stage, running) {
            Stage::Unread(envelope) => Some((envelope, cancelled)),
            stage @ (Stage::Running { .. } | Stage::Settling { .. }) => {
                self.stage = stage;
                None
            }
        }
    }

    pub(super) fn call(&mut self, call: Call, ending: Option<CancellationReason>, now: Instant, config: &WorkerConfig) -> ControlFlow<Vec<Command>, Vec<Command>> {
        let Stage::Running { workflow, timeout, .. } = &mut self.stage else { return ControlFlow::Continue(Vec::new()) };
        ControlFlow::Continue(match call {
            Call::Ask { request, action, reply } => {
                let overrun = timeout.filter(|at| *at <= now).map(|_| CancellationReason::Timeout);
                workflow.ask(request, action, overrun.or(ending), reply)
            }
            Call::End { request, failure } => {
                workflow.end(request, failure);
                workflow.turns().collect()
            }
            Call::Complete { outcome, reply } => match workflow.conclude(outcome) {
                None => return ControlFlow::Break(vec![Command::Completed(reply, Ok(()))]),
                Some((outcome, answer)) => {
                    self.settle(self.change(outcome, now, config), answer, Some(reply), now);
                    Vec::new()
                }
            },
        })
    }

    pub(super) fn recorded(&mut self, request: u32, answer: Result<Answer, JobsError>, now: Instant, config: &WorkerConfig) -> ControlFlow<Vec<Command>, Vec<Command>> {
        let Stage::Running { workflow, cancellation, .. } = &mut self.stage else { return ControlFlow::Continue(Vec::new()) };
        let ended = match &answer {
            Ok(Answer::Suspended) => Some(Cancellation { reason: CancellationReason::Suspended, until: None }),
            Err(refusal) if refusal.code() == Some(ErrorCode::LeaseExpired) => Some(Cancellation { reason: CancellationReason::Lost, until: Some(now + config.grace_period.get()) }),
            Ok(Answer::Opened(_) | Answer::Recorded(_)) | Err(_) => None,
        };
        let mut commands = workflow.recorded(request, answer).into_iter().collect::<Vec<_>>();
        match ended {
            Some(_) => {
                cancellation.send_replace(ended);
                ControlFlow::Break(commands)
            }
            None => {
                commands.extend(workflow.turns());
                ControlFlow::Continue(commands)
            }
        }
    }

    // --- [DEADLINES]

    pub(super) fn deadlines(&self, config: &WorkerConfig) -> impl Iterator<Item = Instant> {
        let timeout = match self.stage {
            Stage::Running { timeout, .. } => timeout,
            Stage::Unread(_) | Stage::Settling { .. } => None,
        };
        let grace_period = config.grace_period.get();
        timeout.into_iter().flat_map(move |at| [at, at + grace_period])
    }

    pub(super) fn expire(&mut self, now: Instant, handling_until: Option<Instant>, config: &WorkerConfig) {
        let Stage::Running { cancellation, timeout, .. } = &self.stage else { return };
        let until = timeout.map(|at| at + config.grace_period.get());
        match handling_until.into_iter().chain(until).filter(|at| *at <= now).min() {
            Some(ended) => self.give_back(ended, config),
            None if timeout.is_some_and(|at| at <= now) => _ = cancellation.send_if_modified(|latest| latest.replace(Cancellation { reason: CancellationReason::Timeout, until }).is_none()),
            None => {}
        }
    }

    pub(super) fn give_back(&mut self, ended: Instant, config: &WorkerConfig) {
        let change = match &self.stage {
            Stage::Settling { .. } => return,
            Stage::Unread(_) => DeliveryChange::Release,
            Stage::Running { cancellation, timeout, .. } => {
                let (reason, change) = match timeout.filter(|at| *at <= ended) {
                    Some(_) => (CancellationReason::Timeout, self.change(Outcome::Retry { delay: None, reason: None }, ended, config)),
                    None => (CancellationReason::Shutdown, DeliveryChange::Release),
                };
                cancellation.send_replace(Some(Cancellation { reason, until: Some(ended) }));
                change
            }
        };
        self.settle(change, Ok(()), None, ended);
    }

    // --- [SETTLEMENT]

    fn change(&self, outcome: Outcome, ended: Instant, config: &WorkerConfig) -> DeliveryChange {
        let has_timed_out = self.deadlines(config).any(|at| at <= ended);
        config.retry.settle(&self.lease, match outcome {
            Outcome::Retry { delay, reason } => Outcome::Retry { delay, reason: reason.or_else(|| config.timeout_reason().filter(|_| has_timed_out)) },
            outcome @ (Outcome::Completed | Outcome::Failed { .. } | Outcome::Diverged) => outcome,
        })
    }

    fn settle(&mut self, change: DeliveryChange, answer: Result<(), JobsError>, reply: Option<Reply<()>>, now: Instant) {
        (self.stage, self.next_update, self.refusals) = (Stage::Settling { change, answer, reply }, now, 0);
    }

    pub(super) fn update(&mut self, renewal: Instant) -> (Lease, DeliveryChange) {
        self.next_update = renewal;
        let change = match &self.stage {
            Stage::Settling { change, .. } => change.clone(),
            Stage::Unread(_) | Stage::Running { .. } => DeliveryChange::Renew,
        };
        (self.lease, change)
    }

    #[cfg(feature = "postgres")]
    pub(super) fn postpone(&mut self, now: Instant, config: &WorkerConfig) { (self.next_update, self.refusals) = (now + config.busy_interval(self.refusals), self.refusals + 1); }

    pub(super) fn next_lease(&self, now: Instant) -> Option<Instant> {
        match self.stage {
            Stage::Settling { change: DeliveryChange::Retry { delay, .. }, .. } => Some(now + delay),
            Stage::Unread(_) | Stage::Running { .. } | Stage::Settling { .. } => self.is_streamed.then_some(now),
        }
    }

    pub(super) fn end(self, refusal: Option<JobsError>, now: Instant, config: &WorkerConfig) -> Option<Command> {
        match self.stage {
            Stage::Unread(_) => None,
            Stage::Running { cancellation, .. } => {
                cancellation.send_replace(Some(Cancellation { reason: CancellationReason::Lost, until: Some(now + config.grace_period.get()) }));
                None
            }
            Stage::Settling { answer, reply, .. } => reply.map(|reply| Command::Completed(reply, refusal.map_or(answer, Err))),
        }
    }
}
