use core::{mem, ops::ControlFlow, time::Duration};

use jiff::fmt::friendly::SpanPrinter;
use tokio::sync::watch;
use tokio::time::Instant;

use super::workflow::{AFTER_COMPLETION, Workflow};
use super::{Call, Command, Reply, Revocation};
use crate::configuration::{RetryPolicy, WorkerConfig};
use crate::errors::{ErrorCode, JobsError, Pause};
use crate::job::{CancellationReason, DeadLetterCause, Envelope, Lease, Outcome};
use crate::store::{DeliveryChange, LeaseGrant, StepRecord};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Attempt {
    pub(super) lease: Lease,
    deadline: Option<Instant>,
    is_streamed: bool,
    stage: Stage,
    limit: Option<Limit> = None,
    handler: Option<Handler> = None,
    pub(super) handled: Duration = Duration::ZERO,
    update_at: Instant,
    refusals: u32 = 0,
}

#[derive(Debug)]
enum Stage {
    Unread(Envelope),
    Open { workflow: Workflow, waiting: Option<Call> },
    Settling { change: DeliveryChange, completion: Option<Completion> },
    Settled(Option<DeliveryChange>),
}

#[derive(Debug, Clone, Copy)]
struct Limit {
    at: Instant,
    revocation: Revocation,
}

#[derive(Debug)]
struct Handler {
    started: Instant,
    revocation: watch::Sender<Option<Revocation>>,
}

#[derive(Debug)]
struct Completion {
    reply: Reply<()>,
    refusal: Option<JobsError>,
}

impl Completion {
    fn answer(self, refusal: Option<JobsError>) -> Command { Command::Completed(self.reply, refusal.or(self.refusal).map_or(Ok(()), |refusal| Err(Pause::Failed(refusal)))) }
}

impl Attempt {
    pub(super) fn new(LeaseGrant { envelope, remaining }: LeaseGrant, renewal: Instant, now: Instant, config: &WorkerConfig) -> Self {
        let lease = envelope.lease;
        let deadline = remaining.map(|length| now + length);
        let is_streamed = envelope.position.is_some();
        let schema = config.message.as_ref().filter(|_| deadline.is_none_or(|at| at > now));
        let (stage, update_at) = match schema.and_then(|schema| schema.check(&envelope.payload).err()) {
            None => (Stage::Unread(envelope), renewal),
            Some(mismatch) => {
                tracing::error!(job = %lease.id, delivery = %lease.delivery, attempt = lease.attempt.get(), %mismatch, "Payload does not match the schema of its message");
                (Stage::Settling { change: retry(&config.retry, &lease, None, Some(mismatch.to_string()), DeadLetterCause::Invalid), completion: None }, now)
            }
        };
        Self { lease, deadline, is_streamed, stage, update_at, .. }
    }

    pub(super) const fn is_unread(&self) -> bool { matches!(self.stage, Stage::Unread(_)) }

    pub(super) fn is_ready(&self, now: Instant) -> bool { self.is_unread() && self.deadline.is_none_or(|at| at > now) }

    pub(super) const fn is_settling(&self) -> bool {
        match self.stage {
            Stage::Settling { .. } => true,
            Stage::Open { .. } => self.handler.is_none(),
            Stage::Unread(_) | Stage::Settled(_) => false,
        }
    }

    pub(super) const fn is_over(&self) -> bool { self.handler.is_none() && matches!(self.stage, Stage::Settled(_)) }

    pub(super) const fn is_recorded(&self) -> bool { matches!(self.stage, Stage::Settled(Some(DeliveryChange::Done | DeliveryChange::Retry { .. } | DeliveryChange::Dead { .. }))) }

    // --- [HANDLER]

    pub(super) fn start(&mut self, now: Instant, config: &WorkerConfig) -> Option<(Envelope, watch::Receiver<Option<Revocation>>)> {
        match mem::replace(&mut self.stage, Stage::Open { workflow: Workflow::new(self.lease), waiting: None }) {
            Stage::Unread(envelope) => {
                let deadline = self.deadline.map(|at| (at, CancellationReason::Expired));
                let timeout = config.timeout.map(|length| (now + length.get(), CancellationReason::Timeout));
                let first = deadline.into_iter().chain(timeout).min_by_key(|(at, _)| *at);
                let (revocation, revoked) = watch::channel(None);
                self.limit = first.map(|(at, reason)| Limit { at, revocation: Revocation { reason, until: at + config.grace_period.get() } });
                self.handler = Some(Handler { started: now, revocation });
                Some((envelope, revoked))
            }
            stage @ (Stage::Open { .. } | Stage::Settling { .. } | Stage::Settled(_)) => {
                self.stage = stage;
                None
            }
        }
    }

    pub(super) fn started(&self) -> Option<Instant> { self.handler.as_ref().map(|handler| handler.started) }

    fn leave(&mut self, now: Instant) -> Option<Handler> {
        let handler = self.handler.take()?;
        self.limit = self.limit.filter(|limit| limit.at <= now);
        self.handled = now.saturating_duration_since(handler.started);
        Some(handler)
    }

    fn revoke(&mut self, latest: Revocation, now: Instant) { self.leave(now).into_iter().for_each(|handler| _ = handler.revocation.send_replace(Some(latest))); }

    // --- [CALLS]

    pub(super) fn call(&mut self, call: Call, drain: Option<CancellationReason>, now: Instant, config: &WorkerConfig) -> Vec<Command> {
        let ending = self.overrun(now).map(|overrun| overrun.reason).or(drain);
        matches!(call, Call::Abandon).then(|| drop(self.leave(now)));
        match (&mut self.stage, call) {
            (Stage::Open { workflow, .. }, Call::Ask { request, action, reply }) => return workflow.ask(request, action, ending, reply),
            (Stage::Open { workflow, .. }, Call::End { request, failure }) => match workflow.end(request, failure) {
                ControlFlow::Continue(()) => return workflow.turns().collect(),
                ControlFlow::Break(()) => self.stage = Stage::Settled(Some(DeliveryChange::Done)),
            },
            (Stage::Open { workflow, waiting }, call @ (Call::Complete { .. } | Call::Abandon)) if workflow.is_recording() => _ = waiting.get_or_insert(call),
            (Stage::Open { workflow, .. }, Call::Complete { outcome, reply }) => {
                let (outcome, refusal) = workflow.conclude(outcome);
                self.settle(self.change(outcome, now, config), Some(Completion { reply, refusal }), now);
            }
            (Stage::Open { workflow, .. }, Call::Abandon) => match (workflow.abandon(), drain) {
                (Outcome::Retry { .. }, Some(_)) => self.give_back(now, config),
                (outcome, _) => self.settle(self.change(outcome, now, config), None, now),
            },
            (Stage::Settled(_), Call::Ask { reply, .. }) => return vec![Command::Answer(reply, Err(Pause::Failed(AFTER_COMPLETION)))],
            (Stage::Settled(_), Call::Complete { reply, .. }) => return vec![Command::Completed(reply, Ok(()))],
            (Stage::Settled(_), Call::End { .. } | Call::Abandon) | (Stage::Unread(_) | Stage::Settling { .. }, _) => {}
        }
        Vec::new()
    }

    pub(super) fn recorded(&mut self, request: u32, record: Result<StepRecord, JobsError>, drain: Option<CancellationReason>, now: Instant, config: &WorkerConfig) -> Vec<Command> {
        let Stage::Open { workflow, waiting } = &mut self.stage else { return Vec::new() };
        let answer = match record {
            Ok(StepRecord::Suspended) => {
                workflow.suspend(request);
                if let Some(Call::Complete { reply, .. }) = waiting.take() {
                    drop(reply.send(Err(Pause::Suspended)));
                }
                self.withdraw(CancellationReason::Suspended, now, config);
                return Vec::new();
            }
            Err(refusal) if refusal.code() == Some(ErrorCode::LeaseExpired) => {
                self.withdraw(CancellationReason::Lost, now, config);
                return Vec::new();
            }
            Ok(StepRecord::Answered(answer)) => Ok(answer),
            Err(refusal) => Err(refusal),
        };
        let mut commands = workflow.recorded(request, answer).into_iter().chain(workflow.turns()).collect::<Vec<_>>();
        let decided = waiting.take_if(|_| !workflow.is_recording());
        commands.extend(decided.into_iter().flat_map(|call| self.call(call, drain, now, config)));
        commands
    }

    fn withdraw(&mut self, reason: CancellationReason, now: Instant, config: &WorkerConfig) {
        self.revoke(Revocation { reason, until: now + config.grace_period.get() }, now);
        self.stage = Stage::Settled(None);
    }

    // --- [LIMITS]

    pub(super) fn limits(&self) -> impl Iterator<Item = Instant> {
        let deadline = self.deadline.filter(|_| self.is_unread());
        let limit = self.limit.filter(|_| self.handler.is_some());
        deadline.into_iter().chain(limit.into_iter().flat_map(|limit| [limit.at, limit.revocation.until]))
    }

    fn overrun(&self, by: Instant) -> Option<Revocation> { self.limit.filter(|limit| limit.at <= by).map(|limit| limit.revocation) }

    pub(super) fn expire(&mut self, now: Instant, handling_until: Option<Instant>, config: &WorkerConfig) {
        let overrun = self.overrun(now);
        let ends = match (&self.stage, &self.handler) {
            (Stage::Unread(_), _) => self.deadline,
            (Stage::Open { .. } | Stage::Settling { .. } | Stage::Settled(_), Some(_)) => handling_until.into_iter().chain(overrun.map(|overrun| overrun.until)).min(),
            (Stage::Open { .. }, None) => handling_until,
            (Stage::Settling { .. } | Stage::Settled(_), None) => None,
        };
        match (ends.filter(|at| *at <= now), &self.handler, overrun) {
            (Some(ended), ..) => self.give_back(ended, config),
            (None, Some(Handler { revocation, .. }), Some(overrun)) => _ = revocation.send_if_modified(|latest| latest.replace(overrun).is_none()),
            (None, ..) => {}
        }
    }

    pub(super) fn give_back(&mut self, ended: Instant, config: &WorkerConfig) {
        let overrun = self.overrun(ended).map(|overrun| overrun.reason);
        self.revoke(Revocation { reason: overrun.unwrap_or(CancellationReason::Shutdown), until: ended }, ended);
        match (&self.stage, overrun) {
            (Stage::Unread(_), _) if self.deadline.is_some_and(|at| at <= ended) => self.settle(DeliveryChange::Expire, None, ended),
            (Stage::Unread(_), _) | (Stage::Open { .. }, None) => self.settle(DeliveryChange::Release, None, ended),
            (Stage::Open { .. }, Some(_)) => self.settle(self.change(Outcome::Retry { delay: None, reason: None }, ended, config), None, ended),
            (Stage::Settling { .. } | Stage::Settled(_), _) => {}
        }
    }

    // --- [OUTCOMES]

    fn change(&self, outcome: Outcome, ended: Instant, config: &WorkerConfig) -> DeliveryChange {
        match outcome {
            Outcome::Completed => DeliveryChange::Done,
            Outcome::Failed { reason } => DeliveryChange::Dead { cause: DeadLetterCause::Failed, reason },
            Outcome::Diverged => DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason: None },
            Outcome::Retry { delay, reason } => {
                let reason = reason.or_else(|| self.explain(ended, config));
                match self.deadline {
                    Some(at) if at <= ended => DeliveryChange::Dead { cause: DeadLetterCause::Expired, reason },
                    Some(_) | None => retry(&config.retry, &self.lease, delay, reason, DeadLetterCause::Attempts),
                }
            }
        }
    }

    fn explain(&self, ended: Instant, config: &WorkerConfig) -> Option<String> {
        match self.overrun(ended)?.reason {
            CancellationReason::Timeout => config.timeout.map(|limit| format!("ran longer than {}", SpanPrinter::new().unsigned_duration_to_string(&limit.get()))),
            CancellationReason::Expired => Some("ran past the deadline of its job".to_owned()),
            CancellationReason::Shutdown | CancellationReason::Lost | CancellationReason::Suspended => None,
        }
    }

    // --- [UPDATES]

    fn settle(&mut self, change: DeliveryChange, completion: Option<Completion>, now: Instant) { (self.stage, self.update_at, self.refusals) = (Stage::Settling { change, completion }, now, 0); }

    pub(super) fn next_update(&self) -> Option<Instant> { (!matches!(self.stage, Stage::Settled(_))).then_some(self.update_at) }

    pub(super) fn update(&mut self, renewal: Instant) -> (Lease, DeliveryChange) {
        self.update_at = renewal;
        let change = match &self.stage {
            Stage::Settling { change, .. } => change.clone(),
            Stage::Unread(_) | Stage::Open { .. } | Stage::Settled(_) => DeliveryChange::Renew,
        };
        (self.lease, change)
    }

    pub(super) const fn update_again(&mut self, at: Instant) { self.update_at = at; }

    pub(super) fn postpone(&mut self, now: Instant, config: &WorkerConfig) { (self.update_at, self.refusals) = (now + config.busy_interval(self.refusals), self.refusals + 1); }

    pub(super) const fn renewed(&mut self) { self.refusals = 0; }

    pub(super) fn applied(&mut self, refusal: Option<JobsError>) -> Option<Command> {
        match mem::replace(&mut self.stage, Stage::Settled(None)) {
            Stage::Settling { change, completion } => {
                self.stage = Stage::Settled(Some(change));
                completion.map(|completion| completion.answer(refusal))
            }
            stage @ (Stage::Unread(_) | Stage::Open { .. } | Stage::Settled(_)) => {
                self.stage = stage;
                None
            }
        }
    }

    pub(super) fn lost(&mut self, failure: JobsError, now: Instant, config: &WorkerConfig) -> Option<Command> {
        let completion = match mem::replace(&mut self.stage, Stage::Settled(None)) {
            settled @ Stage::Settled(_) => {
                self.stage = settled;
                return None;
            }
            Stage::Settling { completion, .. } => completion,
            Stage::Unread(_) | Stage::Open { .. } => None,
        };
        self.withdraw(CancellationReason::Lost, now, config);
        completion.map(|completion| completion.answer(Some(failure)))
    }

    pub(super) fn next_lease(&self, now: Instant) -> Option<Instant> {
        match &self.stage {
            Stage::Settled(Some(DeliveryChange::Retry { delay, .. })) => Some(self.deadline.map_or(now + *delay, |at| at.min(now + *delay))),
            Stage::Unread(_) | Stage::Open { .. } | Stage::Settling { .. } | Stage::Settled(_) => self.is_streamed.then_some(now),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn retry(policy: &RetryPolicy, lease: &Lease, delay: Option<Duration>, reason: Option<String>, exhausted: DeadLetterCause) -> DeliveryChange {
    match policy.delay(lease, delay) {
        Some(delay) => DeliveryChange::Retry { delay, reason },
        None => DeliveryChange::Dead { cause: exhausted, reason },
    }
}
