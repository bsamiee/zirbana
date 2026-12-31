use core::{iter, mem, time::Duration};

use jiff::fmt::friendly::SpanPrinter;
use tokio::sync::watch;
use tokio::time::Instant;

use super::workflow::Workflow;
use super::{Call, Command, Reply, Revocation};
use crate::configuration::WorkerConfig;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{CancellationReason, DeadLetterCause, Envelope, Lease, Outcome};
use crate::operation::Answer;
use crate::store::{DeliveryChange, Draining, LeaseGrant, LeaseStatus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Attempt {
    pub(super) lease: Lease,
    deadline: Option<Instant>,
    is_streamed: bool,
    handler: Handler,
    record: Record,
    pub(super) handled: Duration = Duration::ZERO,
    pub(super) update_at: Instant,
    refusals: u32 = 0,
}

#[derive(Debug)]
enum Handler {
    Unread(Envelope),
    Running(Running),
    Ended,
}

#[derive(Debug)]
struct Running {
    started: Instant,
    limit: Option<(Instant, CancellationReason)>,
    until: Option<Instant> = None,
    revocation: watch::Sender<Option<Revocation>>,
}

impl Running {
    fn cancel(&mut self, reason: CancellationReason, until: Instant) {
        self.until = iter::chain(self.until, [until]).min();
        self.revocation.send_if_modified(|told| {
            let latest = (*told).max(Some(Revocation { is_final: false, reason }));
            mem::replace(told, latest) != latest
        });
    }
}

#[derive(Debug)]
enum Record {
    Open(Workflow),
    Settling { change: DeliveryChange, completion: Option<(Reply, Result<Answer, JobsError>)>, recording: usize },
    Settled(DeliveryChange),
    Revoked,
}

impl Attempt {
    pub(super) fn new(LeaseGrant { envelope, remaining }: LeaseGrant, renewal: Instant, now: Instant, config: &WorkerConfig) -> Self {
        let lease = envelope.lease;
        let deadline = remaining.map(|length| now + length);
        let is_streamed = envelope.position.is_some();
        let schema = config.message.as_ref().filter(|_| deadline.is_none_or(|at| at > now));
        let (handler, record, update_at) = match schema.and_then(|schema| schema.check(&envelope.payload).err()) {
            None => (Handler::Unread(envelope), Record::Open(Workflow::new(lease)), renewal),
            Some(mismatch) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %mismatch, "Payload does not match the schema of its message");
                (Handler::Ended, Record::Settling { change: config.retry.change(&lease, None, Some(mismatch.to_string()), DeadLetterCause::Invalid), completion: None, recording: 0 }, now)
            }
        };
        Self { lease, deadline, is_streamed, handler, record, update_at, .. }
    }

    pub(super) fn is_ready(&self, now: Instant) -> bool { matches!(self.handler, Handler::Unread(_)) && self.deadline.is_none_or(|at| at > now) }

    pub(super) const fn is_settling(&self) -> bool { matches!(self.record, Record::Settling { .. }) }

    pub(super) const fn is_over(&self) -> bool { matches!((&self.record, &self.handler), (Record::Settled(_) | Record::Revoked, Handler::Unread(_) | Handler::Ended)) }

    pub(super) const fn is_recorded(&self) -> bool { matches!(self.record, Record::Settled(DeliveryChange::Done | DeliveryChange::Retry { .. } | DeliveryChange::Dead { .. })) }

    // --- [HANDLER]

    pub(super) fn start(&mut self, now: Instant, config: &WorkerConfig) -> Option<(Envelope, watch::Receiver<Option<Revocation>>)> {
        let deadline = self.deadline.map(|at| (at, CancellationReason::Expired));
        let timeout = config.timeout.map(|length| (now + length.get(), CancellationReason::Timeout));
        let (revocation, revoked) = watch::channel(None);
        let running = Running { started: now, limit: iter::chain(deadline, timeout).min_by_key(|(at, _)| *at), revocation, .. };
        match mem::replace(&mut self.handler, Handler::Running(running)) {
            Handler::Unread(envelope) => Some((envelope, revoked)),
            handler @ (Handler::Running(_) | Handler::Ended) => {
                self.handler = handler;
                None
            }
        }
    }

    pub(super) const fn started(&self) -> Option<Instant> {
        match &self.handler {
            Handler::Running(running) => Some(running.started),
            Handler::Unread(_) | Handler::Ended => None,
        }
    }

    fn ending(&self) -> Option<CancellationReason> {
        match &self.handler {
            Handler::Running(running) => running.revocation.borrow().map(|told| told.reason),
            Handler::Unread(_) | Handler::Ended => None,
        }
    }

    fn leave(&mut self, ended: Instant, config: &WorkerConfig) {
        self.conclude(None, ended, config);
        self.handled = self.started().map_or(self.handled, |started| ended.saturating_duration_since(started));
        self.handler = Handler::Ended;
    }

    // --- [CALLS]

    pub(super) fn call(&mut self, call: Call, now: Instant, config: &WorkerConfig) -> Vec<Command> {
        let ending = self.ending();
        let answer = match (&mut self.record, call) {
            (_, Call::Leave) => {
                self.leave(now, config);
                None
            }
            (Record::Open(workflow), Call::Ask { request, action, reply }) => workflow.ask(request, action, ending, reply),
            (Record::Open(workflow), Call::End { request, failure }) => {
                if workflow.end(request, failure).is_break() {
                    self.record = Record::Settled(DeliveryChange::Done);
                }
                None
            }
            (Record::Open(_), Call::Complete(outcome, reply)) => {
                self.conclude(Some((outcome, reply)), now, config);
                None
            }
            (Record::Settled(DeliveryChange::Done), Call::Complete(_, reply)) => Some(Command::Answer(reply, Ok(Answer::null()))),
            (Record::Settling { .. } | Record::Settled(_) | Record::Revoked, Call::Ask { .. } | Call::End { .. } | Call::Complete(..)) => None,
        };
        self.advance(answer)
    }

    pub(super) fn recorded(&mut self, request: u32, record: Result<Answer, JobsError>, now: Instant, config: &WorkerConfig) -> Vec<Command> {
        let code = record.as_ref().err().and_then(JobsError::code);
        let answer = match (&mut self.record, record) {
            (_, Err(revoked @ JobsError::Revoked { .. })) => self.withdraw(revoked, now, config),
            (_, Err(_)) if code == Some(ErrorCode::LeaseExpired) => self.withdraw(self.lease.revoked(CancellationReason::Lost), now, config),
            (Record::Open(workflow), record) => workflow.recorded(request, record),
            (Record::Settling { change, recording, .. }, _) => {
                (*recording, self.update_at) = (*recording - 1, now);
                if code == Some(ErrorCode::NonDeterministic) {
                    *change = DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None };
                }
                None
            }
            (Record::Settled(_) | Record::Revoked, _) => None,
        };
        self.advance(answer)
    }

    fn advance(&mut self, answer: Option<Command>) -> Vec<Command> {
        let turns = if let Record::Open(workflow) = &mut self.record { workflow.turns().collect() } else { Vec::new() };
        iter::chain(answer, turns).collect()
    }

    // --- [LIMITS]

    pub(super) fn limits(&self) -> impl Iterator<Item = Instant> {
        let (limit, until) = match &self.handler {
            Handler::Unread(_) => (self.deadline, None),
            Handler::Running(running) => (running.limit.map(|(at, _)| at), running.until),
            Handler::Ended => (None, None),
        };
        iter::chain(limit, until)
    }

    pub(super) fn expire(&mut self, now: Instant, draining: Option<Draining>, config: &WorkerConfig) {
        match &mut self.handler {
            Handler::Unread(_) => {
                let overdue = self.deadline.filter(|at| *at <= now).map(|_| DeliveryChange::Expire);
                if let Some(change) = overdue.or_else(|| draining.map(|_| DeliveryChange::Release)) {
                    self.handler = Handler::Ended;
                    self.settle(change, None, 0, now);
                }
            }
            Handler::Running(running) => {
                let limit = running.limit.filter(|(at, _)| *at <= now).map(|(at, reason)| (reason, at + config.grace_period.get()));
                let drained = draining.map(|draining| (CancellationReason::Shutdown, draining.handling_until));
                iter::chain(limit, drained).for_each(|(reason, until)| running.cancel(reason, until));
                if let Some(ended) = running.until.filter(|at| *at <= now) {
                    running.revocation.send_modify(|told| told.iter_mut().for_each(|told| told.is_final = true));
                    self.leave(ended, config);
                }
            }
            Handler::Ended => {}
        }
    }

    pub(super) fn withdraw(&mut self, refusal: JobsError, now: Instant, config: &WorkerConfig) -> Option<Command> {
        let reason = if let JobsError::Revoked { reason, .. } = refusal { reason } else { CancellationReason::Lost };
        let completion = match mem::replace(&mut self.record, Record::Revoked) {
            Record::Open(_) => None,
            Record::Settling { completion, .. } => completion,
            settled @ (Record::Settled(_) | Record::Revoked) => {
                self.record = settled;
                return None;
            }
        };
        if let Handler::Running(running) = &mut self.handler {
            running.cancel(reason, now + config.grace_period.get());
        }
        completion.map(|(reply, _)| Command::Answer(reply, Err(refusal)))
    }

    // --- [OUTCOMES]

    fn conclude(&mut self, completion: Option<(Outcome, Reply)>, ended: Instant, config: &WorkerConfig) {
        let Record::Open(workflow) = &self.record else { return };
        let ending = self.ending();
        let explanation = match ending {
            Some(CancellationReason::Timeout) => config.timeout.map(|limit| format!("ran longer than {}", SpanPrinter::new().unsigned_duration_to_string(&limit.get()))),
            Some(CancellationReason::Expired) => Some("ran past the deadline of its job".to_owned()),
            Some(CancellationReason::Shutdown | CancellationReason::Lost | CancellationReason::Suspended) | None => None,
        };
        let (outcome, reply) = completion.unzip();
        let is_released = outcome.is_none() && ending == Some(CancellationReason::Shutdown);
        let (recording, (outcome, answer)) = (workflow.recording(), workflow.conclude(outcome, explanation));
        let change = match outcome {
            Outcome::Retry { .. } if is_released => DeliveryChange::Release,
            Outcome::Retry { reason, .. } if self.deadline.is_some_and(|at| at <= ended) => DeliveryChange::Dead { cause: DeadLetterCause::Expired, reason },
            Outcome::Retry { delay, reason } => config.retry.change(&self.lease, delay, reason, DeadLetterCause::Attempts),
            Outcome::Failed { reason } => DeliveryChange::Dead { cause: DeadLetterCause::Failed, reason },
            Outcome::Diverged => DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None },
            Outcome::Completed => DeliveryChange::Done,
        };
        self.settle(change, reply.map(|reply| (reply, answer)), recording, ended);
    }

    // --- [UPDATES]

    fn settle(&mut self, change: DeliveryChange, completion: Option<(Reply, Result<Answer, JobsError>)>, recording: usize, now: Instant) {
        (self.record, self.update_at, self.refusals) = (Record::Settling { change, completion, recording }, now, 0);
    }

    pub(super) fn next_update(&self) -> Option<Instant> { matches!(self.record, Record::Open(_) | Record::Settling { .. }).then_some(self.update_at) }

    pub(super) fn update(&mut self, renewal: Instant) -> (Lease, DeliveryChange) {
        self.update_at = renewal;
        let change = match &self.record {
            Record::Settling { change, recording: 0, .. } => change.clone(),
            Record::Open(_) | Record::Settling { .. } | Record::Settled(_) | Record::Revoked => DeliveryChange::Renew,
        };
        (self.lease, change)
    }

    pub(super) fn updated(&mut self, change: &DeliveryChange, status: LeaseStatus, now: Instant, config: &WorkerConfig) -> Option<Command> {
        let refusal = match (status, change) {
            (LeaseStatus::Lost, _) => return self.withdraw(self.lease.revoked(CancellationReason::Lost), now, config),
            (LeaseStatus::Busy, _) => {
                (self.update_at, self.refusals) = (now + config.busy_interval(self.refusals), self.refusals + 1);
                return None;
            }
            (LeaseStatus::Applied, DeliveryChange::Renew) => {
                self.refusals = 0;
                return None;
            }
            (LeaseStatus::Applied, _) => None,
            (LeaseStatus::Diverged, _) => Some(JobsError::Diverged { id: self.lease.id, step: None }),
        };
        match mem::replace(&mut self.record, Record::Revoked) {
            Record::Settling { change, completion, .. } => {
                self.record = Record::Settled(change);
                completion.map(|(reply, answer)| Command::Answer(reply, refusal.map_or(answer, Err)))
            }
            record @ (Record::Open(_) | Record::Settled(_) | Record::Revoked) => {
                self.record = record;
                None
            }
        }
    }

    pub(super) fn next_lease(&self, now: Instant) -> Option<Instant> {
        match &self.record {
            Record::Settled(DeliveryChange::Retry { delay, .. }) => Some(self.deadline.map_or(now + *delay, |at| at.min(now + *delay))),
            Record::Open(_) | Record::Settling { .. } | Record::Settled(_) | Record::Revoked => self.is_streamed.then_some(now),
        }
    }
}
