use core::mem;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{WorkerConfig, WorkerEvent};
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, DeadLetterCause, Envelope, Lease, Outcome};
use crate::retry::RetryPolicy;
use crate::schedule::{MissedTimes, Schedule};
use crate::workflow::{OperationKind, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

pub(crate) type Recorded = Result<Option<Box<RawValue>>, JobsError>;
pub(crate) type Reply = oneshot::Sender<Recorded>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum DeliveryChange {
    Renew,
    Done,
    Release,
    #[display("retry")]
    Retry(Duration),
    #[display("{_0}")]
    Dead(DeadLetterCause),
}

impl DeliveryChange {
    fn settling(outcome: Outcome, lease: &Lease, retry: &RetryPolicy) -> Self {
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed => Self::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => Self::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { delay: _ } if lease.attempt >= retry.attempts => Self::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay } => Self::Retry(delay.map_or_else(|| retry.backoff(&lease.id, lease.attempt), PositiveDuration::get)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(type_name = "text", rename_all = "lowercase"))]
pub(crate) enum LeaseStatus {
    Applied,
    #[cfg(feature = "postgres")]
    Busy,
    Lost,
}

#[derive(Debug)]
pub(crate) struct Leased {
    pub(crate) envelopes: Vec<Envelope>,
    pub(crate) deadline: Instant,
    pub(crate) again: Option<Instant>,
}

#[derive(Debug)]
pub(crate) enum Input {
    Tick,
    Changed,
    ShutdownRequested,
    Polled(Option<u16>),
    Completed(Completion, Reply),
    StepRequested(StepRequest, Reply),
    StepRecorded { delivery: String, kind: OperationKind, recorded: Recorded, reply: Reply },
    Leased(Result<Leased, JobsError>),
    Updated { deadline: Instant, result: Result<Vec<(Lease, DeliveryChange, LeaseStatus)>, JobsError> },
    Scheduled(Result<Option<Timestamp>, JobsError>),
}

#[derive(Debug)]
pub(crate) enum Command {
    Deliver(Result<WorkerEvent, JobsError>),
    Answer(Reply, Recorded),
    RecordStep(StepRequest, Reply),
    Lease(NonZero<u16>),
    Update(Vec<(Lease, DeliveryChange)>),
    EnqueueScheduled { name: String, slot: Timestamp, first: bool },
}

// --- [STATE]

#[derive(Debug)]
enum Stage {
    Unread(Envelope),
    Running,
    Cancelled,
    Settling(DeliveryChange, Option<Reply>),
    Ended,
}

#[derive(Debug)]
struct HeldJob {
    lease: Lease,
    stage: Stage,
    notice: Option<CancellationReason>,
    replayed: u32,
    deadline: Instant,
    times_out: Option<Instant>,
    next: Instant,
}

impl HeldJob {
    const fn change(&self) -> Option<DeliveryChange> {
        match self.stage {
            Stage::Unread(_) | Stage::Running => Some(DeliveryChange::Renew),
            Stage::Settling(change, _) => Some(change),
            Stage::Cancelled | Stage::Ended => None,
        }
    }

    const fn is_handled(&self) -> bool { matches!(self.stage, Stage::Running | Stage::Cancelled) }

    fn settle(&mut self, change: DeliveryChange, reply: Option<Reply>, now: Instant) { (self.stage, self.next) = (Stage::Settling(change, reply), now); }

    fn cancel(&mut self, reason: CancellationReason) { self.notice = self.is_handled().then_some(reason).or(self.notice); }

    fn end(&mut self, answer: Recorded) -> Option<Command> {
        self.cancel(CancellationReason::Lost);
        match mem::replace(&mut self.stage, Stage::Ended) {
            Stage::Settling(_, reply) => reply.map(|reply| Command::Answer(reply, answer)),
            Stage::Unread(_) | Stage::Running | Stage::Cancelled | Stage::Ended => None,
        }
    }

    fn advance(&mut self, now: Instant, stopping: Option<Instant>) {
        match self.stage {
            Stage::Settling(..) | Stage::Ended => {}
            _ if self.deadline <= now => drop(self.end(Ok(None))),
            Stage::Unread(_) if stopping.is_some() => self.settle(DeliveryChange::Release, None, now),
            Stage::Running | Stage::Cancelled if stopping.is_some_and(|until| until <= now) => {
                self.cancel(CancellationReason::Shutdown);
                self.settle(DeliveryChange::Release, None, now);
            }
            Stage::Running if self.times_out.is_some_and(|limit| limit <= now) => {
                self.cancel(CancellationReason::Timeout);
                self.stage = Stage::Cancelled;
            }
            Stage::Unread(_) | Stage::Running | Stage::Cancelled => {}
        }
    }

    fn updated(&mut self, change: DeliveryChange, status: LeaseStatus, deadline: Instant, next: (Instant, Instant)) -> Option<Command> {
        match (change, status, &self.stage) {
            #[cfg(feature = "postgres")]
            (_, LeaseStatus::Busy, _) => {
                (self.deadline, self.next) = (deadline, next.1);
                None
            }
            (DeliveryChange::Renew, _, Stage::Settling(..) | Stage::Ended) => None,
            (DeliveryChange::Renew, LeaseStatus::Applied, _) => {
                (self.deadline, self.next) = (deadline, next.0);
                None
            }
            (_, LeaseStatus::Applied, _) => self.end(Ok(None)),
            (_, LeaseStatus::Lost, _) => self.end(Err(self.lease.lost())),
        }
    }

    fn recorded(&mut self, kind: OperationKind, recorded: &Recorded, now: Instant) {
        match recorded.as_ref().map_err(JobsError::code) {
            Ok(Some(_)) => self.replayed += 1,
            Ok(None) if kind != OperationKind::Step => self.stage = Stage::Ended,
            Err(Some(ErrorCode::LeaseExpired)) => drop(self.end(Ok(None))),
            Err(Some(ErrorCode::NonDeterministic)) => {
                self.cancel(CancellationReason::Lost);
                self.settle(DeliveryChange::Dead(DeadLetterCause::Diverged), None, now);
            }
            Ok(None) | Err(_) => {}
        }
    }

    fn times(&self) -> [Option<Instant>; 3] {
        let is_leased = !matches!(self.stage, Stage::Settling(..) | Stage::Ended);
        [self.change().map(|_| self.next), is_leased.then_some(self.deadline), self.times_out.filter(|_| is_leased)]
    }
}

#[derive(Debug)]
struct Cursor {
    schedule: Schedule,
    opened: Timestamp,
    last: Option<Timestamp>,
}

impl Cursor {
    fn due(&self, wall: Timestamp) -> Option<Timestamp> {
        let Self { schedule: Schedule { cron, missed, .. }, opened, last } = self;
        match (missed, *last) {
            (MissedTimes::All, Some(last)) => cron.following(last),
            (MissedTimes::All, None) => cron.newest(*opened).or_else(|| cron.newest(wall)),
            (MissedTimes::Newest | MissedTimes::Skip, last) => cron.newest(wall).filter(|&newest| last.is_none_or(|last| last < newest)),
        }
        .filter(|&slot| slot <= wall)
    }

    fn next(&self, now: Instant, wall: Timestamp) -> Option<Instant> {
        let wait = self.schedule.cron.following(wall)?.duration_since(wall).clamp(SignedDuration::ZERO, SignedDuration::from_mins(1));
        now.checked_add(wait.unsigned_abs())
    }
}

#[derive(Debug)]
pub(crate) struct WorkerState {
    config: WorkerConfig,
    cursor: Option<Cursor>,
    held: Vec<HeldJob>,
    slots: Option<u16>,
    next_lease: Option<Instant>,
    next_update: Option<Instant>,
    next_schedule: Option<Instant>,
    changed: bool,
    failure: Option<JobsError>,
    stopping: Option<Instant>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkerState {
    pub(crate) fn new(mut config: WorkerConfig, now: Instant, wall: Timestamp) -> Self {
        let cursor = config.schedule.take().map(|schedule| {
            let last = (schedule.missed == MissedTimes::Skip).then_some(wall);
            Cursor { schedule, opened: wall, last }
        });
        Self { config, cursor, held: Vec::new(), slots: None, next_lease: Some(now), next_update: Some(now), next_schedule: Some(now), changed: false, failure: None, stopping: None }
    }

    pub(crate) fn step(&mut self, input: Input, now: Instant, wall: Timestamp, can_deliver: bool) -> (Vec<Command>, ControlFlow<Result<(), JobsError>, Option<Instant>>) {
        let answers = self.apply(input, now);
        self.held.iter_mut().for_each(|held| held.advance(now, self.stopping));
        let event = can_deliver.then(|| self.next_event()).flatten().map(Command::Deliver);
        self.held.retain(|held| held.notice.is_some() || !matches!(held.stage, Stage::Ended));
        let requests = [self.update(now), self.occurrence(now, wall), self.acquisition(now)];
        (answers.into_iter().chain(event).chain(requests.into_iter().flatten()).collect(), self.next(now, wall))
    }

    fn next(&mut self, now: Instant, wall: Timestamp) -> ControlFlow<Result<(), JobsError>, Option<Instant>> {
        match self.stopping.map(|until| until + self.config.lease.get()) {
            Some(_) if self.held.is_empty() && self.next_lease.and(self.next_schedule).is_some() => ControlFlow::Break(self.failure.take().map_or(Ok(()), Err)),
            Some(cutoff) if cutoff <= now => {
                let leases = self.held.iter().filter(|held| !matches!(held.stage, Stage::Ended)).map(|held| held.lease.clone()).collect();
                ControlFlow::Break(Err(JobsError::IncompleteShutdown { leases }))
            }
            cutoff => {
                let occurrence = self.cursor.as_ref().and_then(|cursor| cursor.next(now, wall));
                let times = [self.next_lease, self.next_update, self.next_schedule, occurrence, self.stopping, cutoff].into_iter().chain(self.held.iter().flat_map(HeldJob::times));
                ControlFlow::Continue(times.flatten().filter(|at| *at > now).min())
            }
        }
    }

    // --- [INPUTS]

    fn apply(&mut self, input: Input, now: Instant) -> Vec<Command> {
        let retry = now + self.config.poll_interval.get();
        let mut answers = Vec::new();
        match input {
            Input::Tick => {}
            Input::Changed => self.lease_again(now),
            Input::ShutdownRequested => _ = self.stopping.get_or_insert(now + self.config.grace_period.get()),
            Input::Polled(slots) => self.slots = slots,
            Input::Completed(Completion { id, delivery, outcome }, reply) => match handled(&mut self.held, &id, &delivery, now) {
                Ok(held) => held.settle(DeliveryChange::settling(outcome, &held.lease, &self.config.retry), Some(reply), now),
                Err(lost) => answers.push(Command::Answer(reply, Err(lost))),
            },
            Input::StepRequested(request, reply) => answers.push(match handled(&mut self.held, &request.lease.id, &request.lease.delivery, now) {
                Ok(held) => Command::RecordStep(StepRequest { position: NonZero::new(held.replayed + 1), ..request }, reply),
                Err(lost) => Command::Answer(reply, Err(lost)),
            }),
            Input::StepRecorded { delivery, kind, recorded, reply } => {
                self.held.iter_mut().filter(|held| held.lease.delivery == delivery).for_each(|held| held.recorded(kind, &recorded, now));
                (kind != OperationKind::Step).then(|| self.lease_again(now));
                answers.push(Command::Answer(reply, recorded));
            }
            Input::Leased(Ok(Leased { envelopes, deadline, again })) => {
                self.next_lease = Some(if envelopes.is_empty() && !self.changed { again.unwrap_or(now + Duration::from_hours(1)) } else { now });
                self.changed = false;
                let leased_at = deadline - self.config.lease.get();
                let (next, times_out) = (leased_at + self.config.lease.get() / 2, self.config.timeout.map(|limit| leased_at + limit.get()));
                self.held.extend(envelopes.into_iter().map(|envelope| HeldJob { lease: envelope.lease.clone(), stage: Stage::Unread(envelope), notice: None, replayed: 0, deadline, times_out, next }));
            }
            Input::Scheduled(Ok(last)) => {
                self.next_schedule = Some(last.map_or(retry, |_| now));
                self.cursor.iter_mut().for_each(|cursor| cursor.last = cursor.last.max(last));
                self.lease_again(now);
            }
            Input::Updated { deadline, result: Ok(statuses) } => {
                self.next_update = Some(now);
                statuses.iter().any(|(_, change, _)| *change != DeliveryChange::Renew).then(|| self.lease_again(now));
                let next = (deadline - self.config.lease.get() / 2, retry);
                answers.extend(statuses.into_iter().filter_map(|(lease, change, status)| self.held.iter_mut().find(|held| held.lease == lease)?.updated(change, status, deadline, next)));
            }
            Input::Leased(Err(failure)) => {
                self.next_lease = Some(retry);
                self.failed(failure);
            }
            Input::Scheduled(Err(failure)) => {
                self.next_schedule = Some(retry);
                self.failed(failure);
            }
            Input::Updated { result: Err(failure), .. } => {
                let refused = self.held.iter_mut().filter(|held| !failure.is_transient() && matches!(held.stage, Stage::Settling(..)));
                answers.extend(refused.filter_map(|held| held.end(Err(failure.clone()))));
                self.next_update = Some(retry);
                self.failed(failure);
            }
        }
        answers
    }

    fn failed(&mut self, failure: JobsError) { self.failure = Some(failure).filter(|failure| !failure.is_transient()).or(self.failure.take()); }

    fn lease_again(&mut self, now: Instant) {
        self.changed |= self.next_lease.is_none();
        self.next_lease = self.next_lease.map(|_| now);
    }

    // --- [EVENTS]

    fn next_event(&mut self) -> Option<Result<WorkerEvent, JobsError>> {
        let slots = self.slots?;
        let cancelled = self.held.iter_mut().find_map(|held| held.notice.take().map(|reason| Ok(WorkerEvent::Cancel(Cancellation { lease: held.lease.clone(), reason }))));
        let event = cancelled.or_else(|| self.failure.take().map(Err)).or_else(|| {
            let unread = self.held.iter_mut().find(|held| slots > 0 && matches!(held.stage, Stage::Unread(_)))?;
            match mem::replace(&mut unread.stage, Stage::Running) {
                Stage::Unread(envelope) => Some(Ok(WorkerEvent::Work(envelope))),
                Stage::Running | Stage::Cancelled | Stage::Settling(..) | Stage::Ended => None,
            }
        })?;
        self.slots = None;
        Some(event)
    }

    // --- [REQUESTS]

    fn update(&mut self, now: Instant) -> Option<Command> {
        let next = self.next_update.filter(|at| *at <= now)?;
        let due = self.held.iter().filter(|held| held.next <= now).filter_map(|held| Some((held.lease.clone(), held.change()?))).collect::<Vec<_>>();
        self.next_update = due.is_empty().then_some(next);
        (!due.is_empty()).then_some(Command::Update(due))
    }

    fn occurrence(&mut self, now: Instant, wall: Timestamp) -> Option<Command> {
        let cursor = self.cursor.as_ref().filter(|_| self.stopping.is_none() && self.next_schedule.is_some_and(|at| at <= now))?;
        let slot = cursor.due(wall)?;
        self.next_schedule = None;
        Some(Command::EnqueueScheduled { name: cursor.schedule.name.clone(), slot, first: cursor.schedule.missed == MissedTimes::All && cursor.last.is_none() })
    }

    fn acquisition(&mut self, now: Instant) -> Option<Command> {
        let slots = self.slots.filter(|_| self.stopping.is_none() && self.next_lease.is_some_and(|at| at <= now))?;
        let unread = self.held.iter().filter(|held| matches!(held.stage, Stage::Unread(_))).count();
        let count = NonZero::new(slots.saturating_sub(u16::try_from(unread).unwrap_or(u16::MAX)))?;
        self.next_lease = None;
        Some(Command::Lease(count))
    }
}

fn handled<'held>(held: &'held mut [HeldJob], id: &str, delivery: &str, now: Instant) -> Result<&'held mut HeldJob, JobsError> {
    let is_held = |job: &&mut HeldJob| job.lease.delivery == delivery && job.lease.id == id && job.deadline > now && job.is_handled();
    held.iter_mut().find(is_held).ok_or_else(|| JobsError::LeaseLost { id: id.to_owned(), delivery: delivery.to_owned() })
}
