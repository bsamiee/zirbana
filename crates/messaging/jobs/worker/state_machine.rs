use core::{iter, mem, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

use super::{Draining, RetryPolicy, WorkerConfig, WorkerEvent};
use crate::errors::{ErrorCode, JobsError};
use crate::job::{Cancellation, CancellationReason, DeadLetterCause, Envelope, Lease, Outcome};
use crate::schedule::{MissedTimes, PositiveDuration, Schedule};
use crate::workflow::{Answer, Ask, AttemptSteps, Call, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

pub(crate) type Recorded = Result<Answer, JobsError>;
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
    pub(crate) next_poll: Option<Instant>,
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
            Outcome::Retry { delay, reason } => Self::Retry { delay: truncate_interval(delay.unwrap_or_else(|| retry.backoff(lease.id, lease.attempt))), reason },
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
pub(crate) struct ScheduleState {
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
    Called { id: Uuid, delivery: Uuid, call: Call, reply: Reply },
    StepRecorded { step: StepRequest, recorded: Recorded, reply: Reply },
    Leased { request: LeaseRequest, result: Result<Leased, JobsError> },
    Updated { changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Scheduled { schedule: usize, result: Result<ScheduleState, JobsError> },
}

#[derive(Debug)]
pub(crate) enum Command {
    Deliver(Result<WorkerEvent, JobsError>),
    Answer(Reply, Result<Answer, JobsError>),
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
    is_streamed: bool,
    stage: Stage,
    next_update: Instant,
    steps: AttemptSteps,
    #[cfg_attr(not(feature = "postgres"), expect(dead_code))]
    refusals: u32 = 0,
}

impl HeldJob {
    const fn is_running(&self) -> bool { matches!(self.stage, Stage::Running { .. } | Stage::Cancelled { .. }) }

    fn wakes(&self) -> Instant {
        match self.stage {
            Stage::Running { until: Some(until) } | Stage::Cancelled { until } => until.min(self.next_update),
            Stage::Unread(_) | Stage::Running { until: None } | Stage::Settling { .. } => self.next_update,
        }
    }

    fn settle(&mut self, change: DeliveryChange, reply: Option<Reply>, now: Instant) {
        (self.stage, self.steps, self.next_update, self.refusals) = (Stage::Settling { change, reply }, AttemptSteps::default(), now, 0);
    }

    fn give_back(&mut self, config: &WorkerConfig, now: Instant) {
        let change = match self.stage {
            Stage::Cancelled { .. } => DeliveryChange::settling(Outcome::Retry { delay: None, reason: config.timeout_reason() }, &self.lease, &config.retry),
            Stage::Unread(_) | Stage::Running { .. } | Stage::Settling { .. } => DeliveryChange::Release,
        };
        self.settle(change, None, now);
    }

    fn expire(&mut self, now: Instant, stopping: Option<Instant>, config: &WorkerConfig) -> Option<CancellationReason> {
        match self.stage {
            Stage::Unread(_) if stopping.is_some() => {
                self.give_back(config, now);
                None
            }
            Stage::Running { .. } | Stage::Cancelled { .. } if stopping.is_some_and(|until| until <= now) => {
                self.give_back(config, now);
                Some(CancellationReason::Shutdown)
            }
            Stage::Cancelled { until } if until <= now => {
                self.give_back(config, now);
                None
            }
            Stage::Running { until: Some(until) } if until <= now => {
                self.stage = Stage::Cancelled { until: now + config.grace_period.get() };
                Some(CancellationReason::Timeout)
            }
            Stage::Unread(_) | Stage::Running { .. } | Stage::Cancelled { .. } | Stage::Settling { .. } => None,
        }
    }
}

#[derive(Debug)]
enum Leasing {
    Idle,
    Asked,
    Unanswered(LeaseRequest),
}

// --- [SCHEDULES]

#[derive(Debug)]
struct ScheduleCursor {
    next: Option<Instant>,
    due: Option<Timestamp> = None,
    opened: Option<Timestamp> = None,
}

impl ScheduleCursor {
    fn advance(&mut self, Schedule { cron, missed, .. }: &Schedule, ScheduleState { last, clock }: ScheduleState, now: Instant) {
        let opened = *self.opened.get_or_insert(clock);
        let (newest, after) = match (missed, last) {
            (MissedTimes::All, Some(last)) => (cron.following(last), Some(last)),
            (MissedTimes::All, None) => (cron.newest(opened), None),
            (MissedTimes::Newest, last) => (cron.newest(clock), last),
            (MissedTimes::Skip, last) => (cron.newest(clock), last.max(Some(opened))),
        };
        let next = newest.filter(|&slot| slot <= clock && Some(slot) > after).or_else(|| cron.following(clock));
        let wait = next.map_or(SignedDuration::MAX, |slot| slot.duration_since(clock)).clamp(SignedDuration::ZERO, SignedDuration::from_mins(1));
        self.due = next.filter(|&slot| slot <= clock + wait);
        self.next = Some(now + wait.unsigned_abs());
    }
}

// --- [STATE]

#[derive(Debug)]
pub(crate) struct WorkerState {
    config: Arc<WorkerConfig>,
    next_lease: Option<Instant>,
    cursors: Vec<ScheduleCursor>,
    commands: Vec<Command> = Vec::new(),
    held: BTreeMap<Uuid, HeldJob> = BTreeMap::new(),
    notices: VecDeque<Cancellation> = VecDeque::new(),
    failure: Option<JobsError> = None,
    slots: Option<u16> = None,
    leasing: Leasing = Leasing::Idle,
    next_update: Option<Instant> = None,
    is_updating: bool = false,
    batch: usize = usize::MAX,
    stopping: Option<Instant> = None,
    cutoff: Option<Instant> = None,
}

impl WorkerState {
    pub(crate) fn new(config: Arc<WorkerConfig>, now: Instant) -> Self {
        let cursors = config.schedules.iter().map(|_| ScheduleCursor { next: Some(now), .. }).collect();
        Self { config, next_lease: Some(now), cursors, .. }
    }

    pub(crate) fn step(&mut self, input: Input, now: Instant, wall: Timestamp, can_deliver: bool) -> (Vec<Command>, ControlFlow<Result<(), JobsError>, Option<Instant>>) {
        self.apply(input, now, wall);
        let update = self.update(now);
        let event = can_deliver.then(|| self.next_event(now)).flatten().map(Command::Deliver);
        let requests = [update, event, self.request_leases(now)];
        self.commands.extend(requests.into_iter().flatten());
        let schedules = iter::zip(&mut self.cursors, &self.config.schedules).enumerate().filter(|_| self.stopping.is_none());
        self.commands.extend(schedules.filter_map(|(schedule, (cursor, stated))| {
            cursor.next.take_if(|at| *at <= now)?;
            Some(Command::EnqueueScheduled { schedule, name: stated.name.clone(), due: cursor.due.take() })
        }));
        (mem::take(&mut self.commands), self.next(now))
    }

    pub(crate) fn draining(&self, now: Instant) -> Option<Draining> {
        let (handling_until, shutdown_until) = self.stopping.zip(self.cutoff)?;
        let jobs = |running| self.held.values().filter(|held| held.is_running() == running).map(|held| held.lease.id).collect();
        Some(Draining {
            handling: jobs(true),
            settling: jobs(false),
            leasing: !matches!(self.leasing, Leasing::Idle) && handling_until > now,
            cancellations: self.notices.len(),
            handling_until: handling_until.min(shutdown_until),
            shutdown_until,
        })
    }

    fn next(&mut self, now: Instant) -> ControlFlow<Result<(), JobsError>, Option<Instant>> {
        let is_leasing = !matches!(self.leasing, Leasing::Idle) && self.stopping > Some(now);
        let is_settled = self.held.is_empty() && self.notices.is_empty() && !is_leasing;
        match self.cutoff {
            Some(cutoff) if is_settled || cutoff <= now => ControlFlow::Break(if self.held.is_empty() {
                self.failure.take().map_or(Ok(()), Err)
            } else {
                Err(JobsError::IncompleteShutdown { leases: self.held.values().map(|held| held.lease).collect() })
            }),
            Some(_) | None => {
                let times = [self.next_lease, self.next_update, self.stopping, self.cutoff].into_iter().chain(self.cursors.iter().map(|cursor| cursor.next));
                ControlFlow::Continue(times.flatten().filter(|at| *at > now).min())
            }
        }
    }

    // --- [INPUTS]

    fn apply(&mut self, input: Input, now: Instant, wall: Timestamp) {
        let retry = now + self.config.poll_interval.get().min(self.config.lease.get() / 4);
        match input {
            Input::Tick => {}
            Input::Changed => self.lease_by(Some(now)),
            Input::Polled(slots) => self.slots = slots,
            Input::ShutdownRequested => {
                let until = now + self.config.grace_period.get();
                (self.stopping, self.cutoff, self.next_update) = (Some(until), Some(until + self.config.lease.get()), Some(now));
            }
            Input::Abandoned => {
                self.stopping.get_or_insert(now + self.config.grace_period.get());
                self.cutoff = [self.cutoff, Some(now + self.config.lease.get())].into_iter().flatten().min();
                (self.slots, self.next_update) = (None, Some(now));
                self.notices.clear();
                self.held.values_mut().filter(|held| held.is_running()).for_each(|held| held.give_back(&self.config, now));
            }
            Input::Called { id, delivery, call, reply } =>
                if let Some(held) = active_delivery(&mut self.held, id, delivery) {
                    match call {
                        Call::Ask(ask, number) => self.commands.extend(held.steps.request(held.lease, Ask { delay: ask.delay.map(truncate_interval), ..ask }, number, reply)),
                        Call::Fail { request, reason } => held.steps.fail(request, reason),
                        Call::Check { within } => self.commands.push(Command::Answer(reply, held.steps.check(within))),
                        Call::Complete(Outcome::Completed) if held.steps.completing => {
                            drop(self.held.remove(&delivery));
                            self.lease_by(Some(now));
                            self.commands.push(Command::Answer(reply, Ok(Answer::Settled)));
                            return;
                        }
                        Call::Complete(outcome) => {
                            let outcome = if held.steps.diverged { Outcome::Diverged } else { outcome };
                            let (outcome, reply) = match held.steps.unfinished(None).filter(|_| outcome == Outcome::Completed) {
                                None => (outcome, Some(reply)),
                                Some(unfinished) => {
                                    let reason = Some(unfinished.to_string());
                                    self.commands.push(Command::Answer(reply, Err(unfinished)));
                                    (Outcome::Retry { delay: None, reason }, None)
                                }
                            };
                            held.settle(DeliveryChange::settling(outcome, &held.lease, &self.config.retry), reply, now);
                            self.next_update = Some(now);
                        }
                    }
                    self.commands.extend(held.steps.advance());
                },
            Input::StepRecorded { step, recorded, reply } =>
                if let Some(held) = active_delivery(&mut self.held, step.lease.id, step.lease.delivery) {
                    match &recorded {
                        Ok(Answer::Settled) => drop(self.held.remove(&step.lease.delivery)),
                        Err(failure) if failure.code() == Some(ErrorCode::LeaseExpired) => self.end(step.lease, Err(step.lease.lost()), now),
                        _ => self.commands.extend(held.steps.record(step.id, &recorded)),
                    }
                    self.commands.push(Command::Answer(reply, recorded));
                },
            Input::Leased { result: Ok(Leased { envelopes, deadline, next_poll }), .. } => {
                (self.leasing, self.next_update) = (Leasing::Idle, Some(now));
                self.lease_by(if envelopes.is_empty() { next_poll } else { Some(now) });
                self.held.extend(envelopes.into_iter().map(|envelope| {
                    let (lease, is_streamed) = (envelope.lease, envelope.position.is_some());
                    (lease.delivery, HeldJob { lease, is_streamed, stage: Stage::Unread(envelope), next_update: deadline - self.config.lease.get() / 2, steps: AttemptSteps::default(), .. })
                }));
            }
            Input::Leased { request, result: Err(failure) } => {
                let is_worth_asking = failure.is_transient() && !(request.is_repeated && self.stopping.is_some());
                self.leasing = if is_worth_asking { Leasing::Unanswered(LeaseRequest { is_repeated: true, ..request }) } else { Leasing::Idle };
                self.next_lease = Some(retry);
                self.fail(failure);
            }
            Input::Updated { changes, result: Ok(statuses) } => {
                (self.is_updating, self.next_update, self.batch) = (false, Some(now), self.batch.saturating_mul(2));
                for ((lease, change), status) in iter::zip(changes, statuses) {
                    match status {
                        #[cfg(feature = "postgres")]
                        LeaseStatus::Busy => self.held.get_mut(&lease.delivery).into_iter().for_each(|held| {
                            let wait = Duration::from_millis(5).saturating_mul(2_u32.saturating_pow(held.refusals));
                            (held.next_update, held.refusals) = (retry.min(now + wait), held.refusals + 1);
                        }),
                        LeaseStatus::Applied if change == DeliveryChange::Renew => {}
                        LeaseStatus::Applied => self.end(lease, Ok(Answer::Settled), now),
                        LeaseStatus::Diverged => self.end(lease, Err(JobsError::UnreadSteps { id: lease.id }), now),
                        LeaseStatus::Lost => self.end(lease, Err(lease.lost()), now),
                    }
                }
            }
            Input::Updated { changes, result: Err(failure) } => {
                (self.is_updating, self.next_update, self.batch) = (false, Some(now), changes.len().div_ceil(2));
                match (failure.is_transient(), changes.as_slice()) {
                    (false, [(lease, _)]) => {
                        let is_awaited = matches!(self.held.get(&lease.delivery), Some(HeldJob { stage: Stage::Settling { reply: Some(_), .. }, .. }));
                        (!is_awaited).then(|| self.fail(failure.clone()));
                        self.end(*lease, Err(failure), now);
                    }
                    (is_transient, changes) => {
                        let next = if is_transient { retry } else { now };
                        changes.iter().for_each(|(lease, _)| self.held.get_mut(&lease.delivery).into_iter().for_each(|held| held.next_update = next));
                    }
                }
            }
            Input::Scheduled { schedule, result } => {
                let cursor = iter::zip(&mut self.cursors, &self.config.schedules).nth(schedule);
                match (cursor, result) {
                    (Some((cursor, stated)), Ok(occurrence)) => {
                        let ahead = occurrence.clock.duration_since(wall);
                        if schedule == 0 && cursor.opened.is_none() && ahead.abs() > SignedDuration::from_mins(1) {
                            tracing::warn!(ahead = %format_args!("{ahead:#}"), "Clock of the job store differs from the clock of this machine, schedules follow the store");
                        }
                        cursor.advance(stated, occurrence, now);
                        self.lease_by(Some(now));
                    }
                    (Some((cursor, _)), Err(failure)) => {
                        cursor.next = Some(retry);
                        self.fail(failure);
                    }
                    (None, _) => {}
                }
            }
        }
    }

    fn lease_by(&mut self, due: Option<Instant>) { self.next_lease = [self.next_lease, due].into_iter().flatten().min(); }

    fn fail(&mut self, failure: JobsError) { self.failure = self.failure.take().or((!failure.is_transient()).then_some(failure)); }

    // --- [DELIVERIES]

    fn end(&mut self, lease: Lease, answer: Result<Answer, JobsError>, now: Instant) {
        match self.held.remove(&lease.delivery) {
            Some(HeldJob { stage: Stage::Settling { change, reply }, is_streamed, .. }) => {
                self.lease_by(if let DeliveryChange::Retry { delay, .. } = change { Some(now + delay) } else { is_streamed.then_some(now) });
                self.commands.extend(reply.map(|reply| Command::Answer(reply, answer)));
            }
            Some(HeldJob { stage: Stage::Running { .. } | Stage::Cancelled { .. }, .. }) => self.notices.push_back(Cancellation { lease, reason: CancellationReason::Lost }),
            Some(HeldJob { stage: Stage::Unread(_), .. }) | None => {}
        }
    }

    // --- [EVENTS]

    fn next_event(&mut self, now: Instant) -> Option<Result<WorkerEvent, JobsError>> {
        let slots = self.slots?;
        let told = self.notices.pop_front().map(|notice| Ok(WorkerEvent::Cancel(notice))).or_else(|| self.failure.take().map(Err));
        let event = told.or_else(|| {
            NonZero::new(slots)?;
            let held = self.held.values_mut().find(|held| matches!(held.stage, Stage::Unread(_)))?;
            let until = self.config.timeout.map(|limit| now + limit.get());
            self.next_update = [self.next_update, until].into_iter().flatten().min();
            match mem::replace(&mut held.stage, Stage::Running { until }) {
                Stage::Unread(envelope) => Some(Ok(WorkerEvent::Work(envelope))),
                Stage::Running { .. } | Stage::Cancelled { .. } | Stage::Settling { .. } => None,
            }
        })?;
        self.slots = None;
        Some(event)
    }

    // --- [REQUESTS]

    fn update(&mut self, now: Instant) -> Option<Command> {
        [self.next_update, self.stopping].into_iter().flatten().min().filter(|at| *at <= now)?;
        let expired = self.held.values_mut().filter_map(|held| held.expire(now, self.stopping, &self.config).map(|reason| Cancellation { lease: held.lease, reason }));
        self.notices.extend(expired);
        let mut due = self.held.values_mut().filter(|held| !self.is_updating && held.wakes() <= now).collect::<Vec<_>>();
        due.sort_by_key(|held| held.next_update);
        let changes = due.into_iter().take(self.batch).map(|held| {
            held.next_update = now + self.config.lease.get() / 2;
            (held.lease, if let Stage::Settling { change, .. } = &held.stage { change.clone() } else { DeliveryChange::Renew })
        });
        let changes = changes.collect::<Vec<_>>();
        self.next_update = self.held.values().map(HeldJob::wakes).min();
        (!changes.is_empty()).then(|| {
            self.is_updating = true;
            Command::Update(changes)
        })
    }

    fn request_leases(&mut self, now: Instant) -> Option<Command> {
        self.next_lease.filter(|at| *at <= now)?;
        let request = match &self.leasing {
            Leasing::Asked => None,
            Leasing::Unanswered(request) => Some(Command::RepeatLease(request.clone())),
            Leasing::Idle => {
                let slots = self.slots.filter(|_| self.stopping.is_none())?;
                let unread = self.held.values().filter(|held| matches!(held.stage, Stage::Unread(_))).count();
                NonZero::new(slots.saturating_sub(u16::try_from(unread).unwrap_or(u16::MAX))).map(Command::Lease)
            }
        }?;
        (self.leasing, self.next_lease) = (Leasing::Asked, None);
        Some(request)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn active_delivery(held: &mut BTreeMap<Uuid, HeldJob>, id: Uuid, delivery: Uuid) -> Option<&mut HeldJob> { held.get_mut(&delivery).filter(|held| held.lease.id == id && held.is_running()) }

pub(crate) fn truncate_interval(length: Duration) -> Duration {
    let length = length.min(PositiveDuration::MAX.get());
    Duration::new(length.as_secs(), length.subsec_micros() * 1_000)
}
