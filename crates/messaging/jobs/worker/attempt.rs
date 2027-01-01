use core::{iter, mem, time::Duration};
use std::sync::Arc;

use jiff::fmt::friendly::SpanPrinter;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::{Call, Command, Link, Reply, delivery::Delivery, workflow::Workflow};
use crate::configuration::WorkerConfig;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{CancellationReason, DeadLetterCause, Envelope, Lease, Outcome};
use crate::operation::Answer;
use crate::store::{DeliveryChange, Draining, LeaseGrant, LeaseStatus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Attempt {
    pub(super) lease: Lease,
    limit: Option<(Instant, CancellationReason)>,
    is_streamed: bool,
    handler: Handler,
    record: Record,
    settlement: Option<Reply<()>> = None,
    pub(super) handled: Duration = Duration::ZERO,
    pub(super) update_at: Instant,
    refusals: u32 = 0,
}

impl Attempt {
    pub(super) fn new(LeaseGrant { envelope, remaining }: LeaseGrant, renewal: Instant, now: Instant, config: &WorkerConfig) -> Self {
        let lease = envelope.lease;
        let limit = remaining.map(|length| (now + length, CancellationReason::Expired));
        let is_streamed = envelope.position.is_some();
        let schema = config.message.as_ref().filter(|_| remaining != Some(Duration::ZERO));
        let (handler, record, update_at) = match schema.and_then(|schema| schema.check(&envelope.payload).err()) {
            None => (Handler::Unread(envelope), Record::Open(Workflow::new(lease)), renewal),
            Some(mismatch) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %mismatch, "Payload does not match the schema of its message");
                (Handler::Ended, Record::Settling { change: config.retry.change(&lease, None, Some(mismatch.to_string()), DeadLetterCause::Invalid), refusal: None, recording: 0 }, now)
            }
        };
        Self { lease, limit, is_streamed, handler, record, update_at, .. }
    }

    pub(super) fn is_ready(&self, now: Instant) -> bool { matches!(self.handler, Handler::Unread(_)) && self.limit.is_none_or(|(at, _)| at > now) }
    pub(super) const fn is_settling(&self) -> bool { matches!(self.record, Record::Settling { .. }) }
    pub(super) const fn is_over(&self) -> bool { matches!((&self.record, &self.handler), (Record::Settled(_) | Record::Revoked, Handler::Unread(_) | Handler::Ended)) }
    pub(super) const fn is_recorded(&self) -> bool { matches!(self.record, Record::Settled(DeliveryChange::Done | DeliveryChange::Retry { .. } | DeliveryChange::Dead { .. })) }

    // --- [HANDLER]

    pub(super) fn start(&mut self, now: Instant, config: &WorkerConfig, link: &Arc<Link>) -> Option<Delivery<'static>> {
        let (revocation, revoked) = watch::channel(None);
        match mem::replace(&mut self.handler, Handler::Running(Running { started: now, revocation, .. })) {
            Handler::Unread(envelope) => {
                let timeout = config.timeout.map(|length| (now + length.get(), CancellationReason::Timeout));
                let (settlement, settled) = oneshot::channel();
                (self.limit, self.settlement) = (iter::chain(self.limit, timeout).min_by_key(|(at, _)| *at), Some(settlement));
                Some(Delivery::new(envelope, revoked, settled, Arc::clone(link)))
            }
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
            Handler::Running(running) => *running.revocation.borrow(),
            Handler::Unread(_) | Handler::Ended => None,
        }
    }

    fn leave(&mut self, ended: Instant, config: &WorkerConfig) {
        self.conclude(None, ended, config);
        self.handled = self.started().map_or(self.handled, |started| ended.saturating_duration_since(started));
        self.handler = Handler::Ended;
    }

    // --- [CALLS]

    pub(super) fn call(&mut self, call: Call, now: Instant, config: &WorkerConfig) {
        let ending = self.ending();
        match (&mut self.record, call) {
            (_, Call::Leave) => self.leave(now, config),
            (Record::Open(workflow), Call::Ask { request, action, reply }) => workflow.ask(request, action, ending, reply),
            (Record::Open(workflow), Call::End { request, failure }) =>
                if workflow.end(request, failure).is_break() {
                    self.record = Record::Settled(DeliveryChange::Done);
                    self.answer(Ok(()));
                },
            (Record::Open(_), Call::Complete(outcome)) => self.conclude(Some(outcome), now, config),
            (Record::Settling { .. } | Record::Settled(_) | Record::Revoked, Call::Ask { .. } | Call::End { .. } | Call::Complete(_)) => {}
        }
    }

    pub(super) fn recorded(&mut self, request: u32, record: Result<Answer, JobsError>, now: Instant, config: &WorkerConfig) {
        let code = record.as_ref().err().and_then(JobsError::code);
        if code == Some(ErrorCode::LeaseExpired) {
            let reason = if let Err(JobsError::Revoked { reason, .. }) = record { reason } else { CancellationReason::Lost };
            self.withdraw(reason, now, config);
        }
        match &mut self.record {
            Record::Open(workflow) => workflow.recorded(request, record),
            Record::Settling { change, recording, .. } => {
                (*recording, self.update_at) = (*recording - 1, now);
                if code == Some(ErrorCode::NonDeterministic) {
                    *change = DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None };
                }
            }
            Record::Settled(_) | Record::Revoked => {}
        }
    }

    pub(super) fn turns(&mut self) -> impl Iterator<Item = Command> {
        let workflow = if let Record::Open(workflow) = &mut self.record { Some(workflow) } else { None };
        workflow.into_iter().flat_map(Workflow::turns)
    }

    // --- [LIMITS]

    pub(super) fn limits(&self) -> impl Iterator<Item = Instant> {
        let until = if let Handler::Running(running) = &self.handler { running.until } else { None };
        iter::chain(self.limit.map(|(at, _)| at), until)
    }

    pub(super) fn expire(&mut self, now: Instant, draining: Option<Draining>, config: &WorkerConfig) {
        let limit = self.limit.filter(|(at, _)| *at <= now);
        match &mut self.handler {
            Handler::Unread(_) =>
                if let Some(change) = limit.map(|_| DeliveryChange::Expire).or_else(|| draining.map(|_| DeliveryChange::Release)) {
                    self.handler = Handler::Ended;
                    self.settle(change, None, 0, now);
                },
            Handler::Running(running) => {
                let limited = limit.map(|(at, reason)| (reason, at + config.grace_period.get()));
                let drained = draining.map(|draining| (CancellationReason::Shutdown, draining.handling_until));
                iter::chain(limited, drained).for_each(|(reason, until)| running.cancel(reason, until));
                if let Some(ended) = running.until.filter(|at| *at <= now) {
                    self.leave(ended, config);
                }
            }
            Handler::Ended => {}
        }
    }

    // --- [UPDATES]

    pub(super) fn next_update(&self) -> Option<Instant> { matches!(self.record, Record::Open(_) | Record::Settling { .. }).then_some(self.update_at) }

    pub(super) fn update(&mut self, renewal: Instant) -> (Lease, DeliveryChange) {
        self.update_at = renewal;
        let change = match &self.record {
            Record::Settling { change, recording: 0, .. } => change.clone(),
            Record::Open(_) | Record::Settling { .. } | Record::Settled(_) | Record::Revoked => DeliveryChange::Renew,
        };
        (self.lease, change)
    }

    pub(super) fn updated(&mut self, change: &DeliveryChange, status: LeaseStatus, now: Instant, config: &WorkerConfig) {
        match (status, change) {
            (LeaseStatus::Lost, _) => self.withdraw(CancellationReason::Lost, now, config),
            (LeaseStatus::Busy, _) => (self.update_at, self.refusals) = (now + config.busy_interval(self.refusals), self.refusals + 1),
            (LeaseStatus::Applied, DeliveryChange::Renew) => self.refusals = 0,
            (LeaseStatus::Applied | LeaseStatus::Diverged, _) => {
                let Record::Settling { refusal, .. } = mem::replace(&mut self.record, Record::Settled(change.clone())) else { return };
                let divergence = (status == LeaseStatus::Diverged).then(|| JobsError::Diverged { id: self.lease.id, step: None });
                self.answer(divergence.or(refusal).map_or(Ok(()), Err));
            }
        }
    }

    pub(super) fn next_lease(&self, now: Instant) -> Option<Instant> {
        match &self.record {
            Record::Settled(DeliveryChange::Retry { delay, .. }) => Some(now + *delay),
            Record::Open(_) | Record::Settling { .. } | Record::Settled(_) | Record::Revoked => self.is_streamed.then_some(now),
        }
    }

    // --- [SETTLEMENT]

    fn conclude(&mut self, outcome: Option<Outcome>, ended: Instant, config: &WorkerConfig) {
        let Record::Open(workflow) = &self.record else { return };
        let (ending, recording) = (self.ending(), workflow.recording());
        let explanation = match ending {
            Some(CancellationReason::Timeout) => config.timeout.map(|limit| format!("ran longer than {}", SpanPrinter::new().unsigned_duration_to_string(&limit.get()))),
            Some(CancellationReason::Expired) => Some("ran past the deadline of its job".to_owned()),
            Some(CancellationReason::Shutdown | CancellationReason::Lost | CancellationReason::Suspended) | None => None,
        };
        let retry = |delay, reason| config.retry.change(&self.lease, delay, reason, DeadLetterCause::Attempts);
        drop(self.settlement.take_if(|_| outcome.is_none()));
        let outcome = if workflow.has_diverged { Some(Outcome::Diverged) } else { outcome };
        let (change, refusal) = match (outcome, workflow.unfinished(None)) {
            (None, _) if ending == Some(CancellationReason::Shutdown) => (DeliveryChange::Release, None),
            (None, unfinished) => {
                let left = || unfinished.map_or_else(|| "the handler ended without an outcome".to_owned(), |unfinished| unfinished.to_string());
                (retry(None, Some(explanation.unwrap_or_else(left))), None)
            }
            (Some(Outcome::Completed), None) => (DeliveryChange::Done, None),
            (Some(Outcome::Completed), Some(unfinished)) => (retry(None, Some(unfinished.to_string())), Some(unfinished)),
            (Some(Outcome::Retry { delay, reason }), _) => (retry(delay, reason.or(explanation)), None),
            (Some(Outcome::Failed { reason }), _) => (DeliveryChange::Dead { cause: DeadLetterCause::Failed, reason }, None),
            (Some(Outcome::Diverged), _) => (DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None }, None),
        };
        self.settle(change, refusal, recording, ended);
    }

    fn settle(&mut self, change: DeliveryChange, refusal: Option<JobsError>, recording: usize, now: Instant) {
        (self.record, self.update_at, self.refusals) = (Record::Settling { change, refusal, recording }, now, 0);
    }

    pub(super) fn fail(&mut self, failure: JobsError, now: Instant, config: &WorkerConfig) -> bool {
        let is_awaited = self.settlement.is_some() && self.is_settling();
        is_awaited.then(|| self.answer(Err(failure)));
        self.withdraw(CancellationReason::Lost, now, config);
        is_awaited
    }

    fn withdraw(&mut self, reason: CancellationReason, now: Instant, config: &WorkerConfig) {
        if matches!(self.record, Record::Open(_) | Record::Settling { .. }) {
            if let Handler::Running(running) = &mut self.handler {
                running.cancel(reason, now + config.grace_period.get());
            }
            self.answer(Err(self.lease.revoked(reason)));
            self.record = Record::Revoked;
        }
    }

    fn answer(&mut self, settled: Result<(), JobsError>) { drop(self.settlement.take().map(|settlement| settlement.send(settled))); }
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
    until: Option<Instant> = None,
    revocation: watch::Sender<Option<CancellationReason>>,
}

impl Running {
    fn cancel(&mut self, reason: CancellationReason, until: Instant) {
        self.until = iter::chain(self.until, [until]).min();
        self.revocation.send_if_modified(|told| {
            let latest = (*told).max(Some(reason));
            mem::replace(told, latest) != latest
        });
    }
}

#[derive(Debug)]
enum Record {
    Open(Workflow),
    Settling { change: DeliveryChange, refusal: Option<JobsError>, recording: usize },
    Settled(DeliveryChange),
    Revoked,
}
