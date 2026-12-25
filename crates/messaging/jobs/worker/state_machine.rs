use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, VecDeque};
use std::error::Report;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde_json::value::RawValue;
use tokio::sync::oneshot;
use tokio::time::Instant;
use uuid::Uuid;

use super::{RetryPolicy, WorkerConfig, WorkerEvent};
use crate::duration::PositiveDuration;
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, Completion, DeadLetterCause, Envelope, Lease, Outcome};
use crate::schedule::{MissedTimes, Schedule};
use crate::workflow::{OperationKind, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

pub(crate) type Recorded = Result<Option<Box<RawValue>>, JobsError>;
pub(crate) type Reply = oneshot::Sender<Recorded>;

#[derive(Debug, Clone)]
pub(crate) struct LeaseRequest {
    pub(crate) deliveries: Vec<Uuid>,
    pub(crate) is_repeated: bool,
}

#[derive(Debug)]
pub(crate) struct Leased {
    pub(crate) envelopes: Vec<Envelope>,
    pub(crate) deadline: Instant,
    pub(crate) again: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum DeliveryChange {
    Renew,
    Done,
    Release,
    #[display("retry")]
    Retry {
        delay: Duration,
        reason: Option<String>,
    },
    #[display("{cause}")]
    Dead {
        cause: DeadLetterCause,
        reason: Option<String>,
    },
}

impl DeliveryChange {
    fn settling(outcome: Outcome, lease: &Lease, retry: &RetryPolicy) -> Self {
        match outcome {
            Outcome::Completed => Self::Done,
            Outcome::Failed { reason } => Self::Dead { cause: DeadLetterCause::Failed, reason },
            Outcome::Diverged => Self::Dead { cause: DeadLetterCause::Diverged, reason: None },
            Outcome::Retry { reason, .. } if lease.attempt >= retry.attempts => Self::Dead { cause: DeadLetterCause::Attempts, reason },
            Outcome::Retry { delay, reason } => Self::Retry { delay: delay.map_or_else(|| retry.backoff(lease.id, lease.attempt), PositiveDuration::get), reason },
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
    Diverged,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Occurrence {
    pub(crate) last: Option<Timestamp>,
    pub(crate) clock: Timestamp,
}

#[derive(Debug)]
pub(crate) enum Input {
    Tick,
    Changed,
    ShutdownRequested,
    Abandoned,
    Polled(Option<u16>),
    Completed(Completion, Reply),
    StepRequested(StepRequest, Reply),
    StepRecorded { delivery: Uuid, kind: OperationKind, recorded: Recorded, reply: Reply },
    Leased { request: LeaseRequest, result: Result<Leased, JobsError> },
    Updated { deadline: Instant, changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Scheduled { schedule: usize, result: Result<Occurrence, JobsError> },
}

#[derive(Debug)]
pub(crate) enum Command {
    Deliver(Result<WorkerEvent, JobsError>),
    Answer(Reply, Recorded),
    RecordStep(StepRequest, Reply),
    Lease(NonZero<u16>),
    RepeatLease(LeaseRequest),
    Update(Vec<(Lease, DeliveryChange)>),
    EnqueueScheduled { schedule: usize, name: String, due: Option<Timestamp> },
}

// --- [DELIVERIES]

#[derive(Debug)]
enum Stage {
    Unread(Envelope),
    Running { until: Option<Instant> },
    Cancelled { until: Instant },
    Settling { change: DeliveryChange, reply: Option<Reply> },
}

#[derive(Debug)]
struct HeldJob {
    lease: Lease,
    position: Option<i64>,
    stage: Stage,
    deadline: Instant,
    next_update: Instant,
    replayed: u32,
    steps: Option<VecDeque<(StepRequest, Reply)>>,
}

impl HeldJob {
    const fn is_handled(&self) -> bool { matches!(self.stage, Stage::Running { .. } | Stage::Cancelled { .. }) }

    fn change(&self) -> DeliveryChange {
        match &self.stage {
            Stage::Unread(_) | Stage::Running { .. } | Stage::Cancelled { .. } => DeliveryChange::Renew,
            Stage::Settling { change, .. } => change.clone(),
        }
    }

    fn update_due(&self) -> Option<Instant> {
        match self.stage {
            Stage::Cancelled { until } => (self.next_update < until).then_some(self.next_update),
            Stage::Unread(_) | Stage::Running { .. } | Stage::Settling { .. } => Some(self.next_update),
        }
    }

    fn times(&self) -> [Option<Instant>; 2] {
        let times_out = match self.stage {
            Stage::Running { until } => until,
            Stage::Unread(_) | Stage::Cancelled { .. } | Stage::Settling { .. } => None,
        };
        [self.update_due(), times_out]
    }

    fn settle(&mut self, change: DeliveryChange, reply: Option<Reply>, now: Instant) { (self.stage, self.next_update) = (Stage::Settling { change, reply }, now); }

    fn give_back(&mut self, retry: &RetryPolicy, now: Instant) {
        let change = match self.stage {
            Stage::Cancelled { .. } => DeliveryChange::settling(Outcome::Retry { delay: None, reason: None }, &self.lease, retry),
            Stage::Unread(_) | Stage::Running { .. } | Stage::Settling { .. } => DeliveryChange::Release,
        };
        self.settle(change, None, now);
    }

    fn advance(&mut self, now: Instant, stopping: Option<Instant>, config: &WorkerConfig) -> Option<CancellationReason> {
        match self.stage {
            Stage::Unread(_) if stopping.is_some() => {
                self.give_back(&config.retry, now);
                None
            }
            Stage::Running { .. } | Stage::Cancelled { .. } if stopping.is_some_and(|until| until <= now) => {
                self.give_back(&config.retry, now);
                Some(CancellationReason::Shutdown)
            }
            Stage::Running { until: Some(until) } if until <= now => {
                self.stage = Stage::Cancelled { until: now + config.grace_period.get() };
                Some(CancellationReason::Timeout)
            }
            Stage::Unread(_) | Stage::Running { .. } | Stage::Cancelled { .. } | Stage::Settling { .. } => None,
        }
    }

    fn answers(self, answer: Recorded) -> Vec<Command> {
        let settled = match self.stage {
            Stage::Settling { reply, .. } => reply,
            Stage::Unread(_) | Stage::Running { .. } | Stage::Cancelled { .. } => None,
        };
        let waiting = self.steps.into_iter().flatten().map(|(_, reply)| Command::Answer(reply, Err(self.lease.lost())));
        settled.map(|reply| Command::Answer(reply, answer)).into_iter().chain(waiting).collect()
    }
}

#[derive(Debug)]
enum Leasing {
    Idle,
    Asked,
    Unanswered(LeaseRequest),
}

// --- [SCHEDULES]

#[derive(Debug, Clone, Copy)]
struct Reading {
    opened: Timestamp,
    last: Option<Timestamp>,
    ahead: SignedDuration,
}

impl Reading {
    fn due(&self, Schedule { cron, missed, .. }: &Schedule, clock: Timestamp) -> Option<Timestamp> {
        let newest_after = |last: Option<Timestamp>| cron.newest(clock).filter(|&newest| last.is_none_or(|last| last < newest));
        match (missed, self.last) {
            (MissedTimes::All, Some(last)) => cron.following(last).filter(|&slot| slot <= clock),
            (MissedTimes::All, None) => cron.newest(self.opened).or_else(|| cron.following(self.opened)).filter(|&slot| slot <= clock),
            (MissedTimes::Newest, last) => newest_after(last),
            (MissedTimes::Skip, last) => newest_after(last.max(Some(self.opened))),
        }
    }
}

#[derive(Debug)]
struct Cursor {
    reading: Option<Reading>,
    next: Option<Instant>,
}

impl Cursor {
    fn learn(&mut self, Occurrence { last, clock }: Occurrence, now: Instant, wall: Timestamp) -> bool {
        let earlier = self.reading.replace(Reading { opened: self.reading.map_or(clock, |reading| reading.opened), last, ahead: clock.duration_since(wall) });
        self.next = Some(now);
        earlier.is_some_and(|earlier| earlier.last < last)
    }

    fn advance(&mut self, schedule: usize, stated: &Schedule, now: Instant, wall: Timestamp) -> Option<Command> {
        let asked = match self.reading {
            None => Ok(None),
            Some(reading) => {
                let clock = wall + reading.ahead;
                reading.due(stated, clock).map(Some).ok_or_else(|| stated.cron.following(clock).map(|slot| slot.duration_since(clock)))
            }
        };
        self.next = asked.err().flatten().map(|wait| now + wait.clamp(SignedDuration::ZERO, SignedDuration::from_mins(1)).unsigned_abs());
        asked.ok().map(|due| Command::EnqueueScheduled { schedule, name: stated.name.clone(), due })
    }
}

// --- [STATE]

#[derive(Debug)]
pub(crate) struct WorkerState {
    config: Arc<WorkerConfig>,
    held: BTreeMap<Uuid, HeldJob>,
    notices: BTreeMap<Uuid, Cancellation>,
    failure: Option<JobsError>,
    slots: Option<u16>,
    leasing: Leasing,
    next_lease: Option<Instant>,
    next_update: Option<Instant>,
    batch: usize,
    cursors: Vec<Cursor>,
    stopping: Option<Instant>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkerState {
    pub(crate) fn new(config: Arc<WorkerConfig>, now: Instant) -> Self {
        let cursors = config.schedules.iter().map(|_| Cursor { reading: None, next: Some(now) }).collect();
        Self {
            config,
            held: BTreeMap::new(),
            notices: BTreeMap::new(),
            failure: None,
            slots: None,
            leasing: Leasing::Idle,
            next_lease: Some(now),
            next_update: Some(now),
            batch: usize::MAX,
            cursors,
            stopping: None,
        }
    }

    pub(crate) fn step(&mut self, input: Input, now: Instant, wall: Timestamp, can_deliver: bool) -> (Vec<Command>, ControlFlow<Result<(), JobsError>, Option<Instant>>) {
        let answers = self.apply(input, now, wall);
        self.advance(now);
        let event = can_deliver.then(|| self.next_event(now)).flatten().map(Command::Deliver);
        let (update, occurrences, acquisition) = (self.update(now), self.occurrences(now, wall), self.acquisition(now));
        (answers.into_iter().chain(event).chain(update).chain(acquisition).chain(occurrences).collect(), self.next(now))
    }

    fn next(&mut self, now: Instant) -> ControlFlow<Result<(), JobsError>, Option<Instant>> {
        let cutoff = self.stopping.map(|until| until + self.config.lease.get());
        let is_settled = self.held.is_empty() && matches!(self.leasing, Leasing::Idle);
        match cutoff.map(|cutoff| cutoff <= now) {
            Some(is_over) if is_settled && (is_over || self.notices.is_empty()) => ControlFlow::Break(self.failure.take().map_or(Ok(()), Err)),
            Some(true) => ControlFlow::Break(Err(JobsError::IncompleteShutdown { leases: self.held.values().map(|held| held.lease).collect() })),
            Some(false) | None => {
                let times = [self.next_lease, self.next_update, self.stopping, cutoff].into_iter().chain(self.cursors.iter().map(|cursor| cursor.next));
                ControlFlow::Continue(times.chain(self.held.values().flat_map(HeldJob::times)).flatten().filter(|at| *at > now).min())
            }
        }
    }

    // --- [INPUTS]

    fn apply(&mut self, input: Input, now: Instant, wall: Timestamp) -> Vec<Command> {
        let retry = now + self.config.poll_interval.get();
        match input {
            Input::Tick => Vec::new(),
            Input::Changed => {
                self.lease_by(Some(now));
                Vec::new()
            }
            Input::Polled(slots) => {
                self.slots = slots;
                Vec::new()
            }
            Input::ShutdownRequested => {
                self.stopping.get_or_insert(now + self.config.grace_period.get());
                self.lease_by(Some(now));
                Vec::new()
            }
            Input::Abandoned => {
                (self.stopping, self.slots) = (Some(now), None);
                self.notices.clear();
                self.held.values_mut().filter(|held| held.is_handled()).for_each(|held| held.give_back(&self.config.retry, now));
                self.lease_by(Some(now));
                Vec::new()
            }
            Input::Completed(Completion { id, delivery, outcome }, reply) => match handled(&mut self.held, id, delivery) {
                Some(held) => {
                    held.settle(DeliveryChange::settling(outcome, &held.lease, &self.config.retry), Some(reply), now);
                    self.notices.remove(&delivery);
                    Vec::new()
                }
                None => vec![Command::Answer(reply, Err(JobsError::LeaseLost { id, delivery }))],
            },
            Input::StepRequested(request, reply) => self.request_step(request, reply).into_iter().collect(),
            Input::StepRecorded { delivery, kind, recorded, reply } => {
                let waiting = self.held.get_mut(&delivery).and_then(|held| held.steps.take()).unwrap_or_default();
                self.recorded(delivery, kind, &recorded, now);
                let following = waiting.into_iter().filter_map(|(request, asker)| self.request_step(request, asker));
                iter::once(Command::Answer(reply, recorded)).chain(following).collect()
            }
            Input::Leased { result: Ok(Leased { envelopes, deadline, again }), .. } => {
                self.leasing = Leasing::Idle;
                self.lease_by(if envelopes.is_empty() { again } else { Some(now) });
                let next_update = deadline - self.config.lease.get() / 2;
                self.held.extend(envelopes.into_iter().map(|envelope| {
                    let (lease, position) = (envelope.lease, envelope.position);
                    (lease.delivery, HeldJob { lease, position, stage: Stage::Unread(envelope), deadline, next_update, replayed: 0, steps: None })
                }));
                Vec::new()
            }
            Input::Leased { request, result: Err(failure) } => {
                let is_worth_asking = failure.is_transient() && !(request.is_repeated && self.stopping.is_some());
                self.leasing = if is_worth_asking { Leasing::Unanswered(LeaseRequest { is_repeated: true, ..request }) } else { Leasing::Idle };
                self.next_lease = Some(retry);
                self.fail(failure);
                Vec::new()
            }
            Input::Updated { deadline, changes, result: Ok(statuses) } => {
                (self.next_update, self.batch) = (Some(now), self.batch.saturating_mul(2));
                iter::zip(changes, statuses).flat_map(|((lease, change), status)| self.updated(lease, &change, status, deadline, now)).collect()
            }
            Input::Updated { changes, result: Err(failure), .. } => {
                self.batch = (changes.len() / 2).max(1);
                let next = if failure.is_transient() { retry } else { now };
                self.next_update = Some(next);
                match changes.as_slice() {
                    [(lease, change)] if !failure.is_transient() => self.refused(lease.delivery, change, failure, retry),
                    changes => {
                        changes.iter().for_each(|(lease, _)| self.held.get_mut(&lease.delivery).into_iter().for_each(|held| held.next_update = next));
                        Vec::new()
                    }
                }
            }
            Input::Scheduled { schedule, result: Ok(occurrence) } => {
                let (ahead, is_first) = (occurrence.clock.duration_since(wall), self.cursors.iter().all(|cursor| cursor.reading.is_none()));
                if is_first && ahead.abs() > SignedDuration::from_mins(1) {
                    tracing::warn!(ahead = %format_args!("{ahead:#}"), "Clock of the job store differs from the clock of this machine, schedules follow the store");
                }
                let is_enqueued = self.cursors.get_mut(schedule).is_some_and(|cursor| cursor.learn(occurrence, now, wall));
                self.lease_by(is_enqueued.then_some(now));
                Vec::new()
            }
            Input::Scheduled { schedule, result: Err(failure) } => {
                self.cursors.get_mut(schedule).into_iter().for_each(|cursor| cursor.next = Some(retry));
                self.fail(failure);
                Vec::new()
            }
        }
    }

    fn lease_by(&mut self, due: Option<Instant>) { self.next_lease = [self.next_lease, due].into_iter().flatten().min(); }

    fn fail(&mut self, failure: JobsError) { self.failure = self.failure.take().or_else(|| Some(failure).filter(|failure| !failure.is_transient())); }

    // --- [STEPS]

    fn request_step(&mut self, request: StepRequest, reply: Reply) -> Option<Command> {
        match handled(&mut self.held, request.lease.id, request.lease.delivery) {
            None => Some(Command::Answer(reply, Err(request.lease.lost()))),
            Some(HeldJob { steps: Some(waiting), .. }) => {
                waiting.push_back((request, reply));
                None
            }
            Some(held) => {
                held.steps = Some(VecDeque::new());
                Some(Command::RecordStep(StepRequest { position: NonZero::new(held.replayed + 1), ..request }, reply))
            }
        }
    }

    fn recorded(&mut self, delivery: Uuid, kind: OperationKind, recorded: &Recorded, now: Instant) {
        let held = self.held.get_mut(&delivery).filter(|held| held.is_handled());
        match (held, recorded.as_ref().map_err(JobsError::code)) {
            (Some(held), Ok(Some(_))) => held.replayed += 1,
            (Some(_), Ok(None)) if kind != OperationKind::Step => {
                self.held.remove(&delivery);
                self.notices.remove(&delivery);
                self.lease_by(Some(now));
            }
            (Some(_), Err(Some(ErrorCode::LeaseExpired))) => drop(self.lose(delivery)),
            (Some(held), Err(Some(ErrorCode::NonDeterministic))) => {
                self.notices.insert(delivery, Cancellation { lease: held.lease, reason: CancellationReason::Lost });
                let reason = recorded.as_ref().err().map(|error| Report::new(error).to_string());
                held.settle(DeliveryChange::Dead { cause: DeadLetterCause::Diverged, reason }, None, now);
            }
            (None, _) | (Some(_), Ok(None) | Err(_)) => {}
        }
    }

    // --- [DELIVERIES]

    fn advance(&mut self, now: Instant) {
        self.notices.extend(self.held.values_mut().filter_map(|held| {
            let reason = held.advance(now, self.stopping, &self.config)?;
            Some((held.lease.delivery, Cancellation { lease: held.lease, reason }))
        }));
    }

    fn lose(&mut self, delivery: Uuid) -> Vec<Command> {
        self.held.remove(&delivery).map_or_else(Vec::new, |held| {
            let lease = held.lease;
            self.notices.extend(held.is_handled().then_some((delivery, Cancellation { lease, reason: CancellationReason::Lost })));
            held.answers(Err(lease.lost()))
        })
    }

    fn updated(&mut self, lease: Lease, change: &DeliveryChange, status: LeaseStatus, deadline: Instant, now: Instant) -> Vec<Command> {
        match (self.held.get_mut(&lease.delivery), change, status) {
            (None, ..) | (Some(HeldJob { stage: Stage::Settling { .. }, .. }), DeliveryChange::Renew, _) => Vec::new(),
            #[cfg(feature = "postgres")]
            (Some(held), _, LeaseStatus::Busy) => {
                (held.deadline, held.next_update) = (deadline, now + self.config.poll_interval.get());
                Vec::new()
            }
            (Some(held), DeliveryChange::Renew, LeaseStatus::Applied) => {
                (held.deadline, held.next_update) = (deadline, deadline - self.config.lease.get() / 2);
                Vec::new()
            }
            (Some(_), DeliveryChange::Renew, LeaseStatus::Lost | LeaseStatus::Diverged) => self.lose(lease.delivery),
            (Some(_), change, LeaseStatus::Applied) => self.settled(lease.delivery, change, Ok(None), now),
            (Some(_), change, LeaseStatus::Diverged) => self.settled(lease.delivery, change, Err(JobsError::UnreadSteps { id: lease.id }), now),
            (Some(_), change, LeaseStatus::Lost) => self.settled(lease.delivery, change, Err(lease.lost()), now),
        }
    }

    fn settled(&mut self, delivery: Uuid, change: &DeliveryChange, answer: Recorded, now: Instant) -> Vec<Command> {
        self.held.remove(&delivery).map_or_else(Vec::new, |held| {
            self.lease_by(match change {
                DeliveryChange::Retry { delay, .. } => now.checked_add(*delay),
                DeliveryChange::Done | DeliveryChange::Dead { .. } => held.position.map(|_| now),
                DeliveryChange::Renew | DeliveryChange::Release => None,
            });
            held.answers(answer)
        })
    }

    fn refused(&mut self, delivery: Uuid, change: &DeliveryChange, failure: JobsError, retry: Instant) -> Vec<Command> {
        match self.held.get_mut(&delivery) {
            Some(HeldJob { stage: Stage::Settling { reply: Some(_), .. }, .. }) if *change != DeliveryChange::Renew => {
                self.held.remove(&delivery).map_or_else(Vec::new, |held| held.answers(Err(failure)))
            }
            held => {
                held.into_iter().for_each(|held| held.next_update = retry);
                self.fail(failure);
                Vec::new()
            }
        }
    }

    // --- [EVENTS]

    fn next_event(&mut self, now: Instant) -> Option<Result<WorkerEvent, JobsError>> {
        let slots = self.slots?;
        let cancelled = self.notices.pop_first().map(|(_, notice)| Ok(WorkerEvent::Cancel(notice)));
        let event = cancelled.or_else(|| self.failure.take().map(Err)).or_else(|| {
            let is_ready = |held: &&HeldJob| slots > 0 && held.deadline > now && matches!(held.stage, Stage::Unread(_));
            let (_, delivery) = self.held.values().filter(is_ready).map(|held| (held.position, held.lease.delivery)).min()?;
            let running = Stage::Running { until: self.config.timeout.and_then(|limit| now.checked_add(limit.get())) };
            match mem::replace(&mut self.held.get_mut(&delivery)?.stage, running) {
                Stage::Unread(envelope) => Some(Ok(WorkerEvent::Work(envelope))),
                Stage::Running { .. } | Stage::Cancelled { .. } | Stage::Settling { .. } => None,
            }
        })?;
        self.slots = None;
        Some(event)
    }

    // --- [REQUESTS]

    fn update(&mut self, now: Instant) -> Option<Command> {
        self.next_update.filter(|at| *at <= now)?;
        let mut due = self.held.values().filter(|held| held.update_due().is_some_and(|at| at <= now)).collect::<Vec<_>>();
        due.sort_by_key(|held| held.next_update);
        let changes = due.into_iter().take(self.batch).map(|held| (held.lease, held.change())).collect::<Vec<_>>();
        (!changes.is_empty()).then(|| {
            self.next_update = None;
            Command::Update(changes)
        })
    }

    fn occurrences(&mut self, now: Instant, wall: Timestamp) -> Vec<Command> {
        let open = self.cursors.iter_mut().zip(&self.config.schedules).enumerate().filter(|_| self.stopping.is_none());
        open.filter(|(_, (cursor, _))| cursor.next.is_some_and(|at| at <= now)).filter_map(|(schedule, (cursor, stated))| cursor.advance(schedule, stated, now, wall)).collect()
    }

    fn acquisition(&mut self, now: Instant) -> Option<Command> {
        self.next_lease.filter(|at| *at <= now)?;
        let command = match mem::replace(&mut self.leasing, Leasing::Asked) {
            Leasing::Unanswered(request) => Ok(Command::RepeatLease(request)),
            Leasing::Idle => self.wanted().map(Command::Lease).ok_or(Leasing::Idle),
            Leasing::Asked => Err(Leasing::Asked),
        };
        match command {
            Ok(command) => {
                self.next_lease = None;
                Some(command)
            }
            Err(leasing) => {
                self.leasing = leasing;
                None
            }
        }
    }

    fn wanted(&self) -> Option<NonZero<u16>> {
        let slots = self.slots.filter(|_| self.stopping.is_none())?;
        let unread = self.held.values().filter(|held| matches!(held.stage, Stage::Unread(_))).count();
        NonZero::new(slots.saturating_sub(u16::try_from(unread).unwrap_or(u16::MAX)))
    }
}

fn handled(held: &mut BTreeMap<Uuid, HeldJob>, id: Uuid, delivery: Uuid) -> Option<&mut HeldJob> { held.get_mut(&delivery).filter(|held| held.lease.id == id && held.is_handled()) }
