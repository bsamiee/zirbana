use core::{iter, mem, num::NonZero, ops::ControlFlow};
use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::Arc;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::attempt::{Attempt, Call, Cancellation, Reply};
use super::workflow::Answer;
use super::{Draining, WorkerConfig};
use crate::errors::JobsError;
use crate::job::{CancellationReason, Envelope, Lease};
use crate::schedule::{MissedTimes, Schedule};
use crate::store::{DeliveryChange, LeaseRequest, LeaseStatus, Leased, ScheduleState, StepRequest};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXCHANGE]

#[derive(Debug)]
pub(crate) enum Input {
    Tick,
    Changed,
    ShutdownRequested,
    Abandoned,
    Called { delivery: Uuid, call: Call },
    Recorded { delivery: Uuid, request: u32, answer: Result<Answer, JobsError> },
    Leased(Result<Leased, JobsError>),
    Updated { changes: Vec<(Lease, DeliveryChange)>, result: Result<Vec<LeaseStatus>, JobsError> },
    Scheduled { schedule: usize, result: Result<ScheduleState, JobsError> },
}

#[derive(Debug)]
pub(crate) enum Command {
    Ready,
    Answer(Reply<Answer>, Result<Answer, JobsError>),
    Completed(Reply<()>, Result<(), JobsError>),
    Record { request: u32, step: StepRequest },
    Lease(Arc<LeaseRequest>),
    Update(Vec<(Lease, DeliveryChange)>),
    EnqueueScheduled { schedule: usize, name: String, due: Option<Timestamp> },
}

// --- [LEASES]

#[derive(Debug)]
enum Leasing {
    Idle,
    Asked { request: Arc<LeaseRequest>, at: Instant },
    Unanswered(Arc<LeaseRequest>),
}

impl Leasing {
    fn submitted(&self) -> Option<&[Uuid]> {
        match self {
            Self::Idle => None,
            Self::Asked { request, .. } | Self::Unanswered(request) => request.submitted(),
        }
    }
}

// --- [SCHEDULES]

#[derive(Debug)]
struct ScheduleCursor {
    schedule: Schedule,
    next: Option<Instant>,
    due: Option<Timestamp> = None,
    opened: Option<Timestamp> = None,
}

impl ScheduleCursor {
    fn enqueue(&mut self, schedule: usize, now: Instant) -> Option<Command> {
        self.next.take_if(|at| *at <= now)?;
        Some(Command::EnqueueScheduled { schedule, name: self.schedule.name.clone(), due: self.due.take() })
    }

    fn advance(&mut self, ScheduleState { last, clock }: ScheduleState, now: Instant) {
        let Schedule { cron, missed, .. } = &self.schedule;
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

// --- [WORKER]

#[derive(Debug)]
pub(super) struct WorkerState {
    config: Arc<WorkerConfig>,
    cursors: Vec<ScheduleCursor>,
    next_lease: Option<Instant>,
    leasing: Leasing = Leasing::Idle,
    attempts: BTreeMap<Uuid, Attempt> = BTreeMap::new(),
    batch: usize = usize::MAX,
    is_updating: bool = false,
    shutdown: Option<Shutdown> = None,
    failure: Option<JobsError> = None,
}

#[derive(Debug, Clone, Copy)]
struct Shutdown {
    handling_until: Instant,
    until: Instant,
}

impl WorkerState {
    pub(super) fn new(config: Arc<WorkerConfig>, now: Instant) -> Self {
        let cursors = config.schedules.iter().cloned().map(|schedule| ScheduleCursor { schedule, next: Some(now), .. }).collect();
        Self { config, cursors, next_lease: Some(now), .. }
    }

    pub(super) fn step(&mut self, input: Input, now: Instant, wall: Timestamp, slots: Option<u16>) -> (Vec<Command>, ControlFlow<Result<(), JobsError>, Option<Instant>>) {
        let (handling_until, ending) = self.shutdown.map(|shutdown| (shutdown.handling_until, CancellationReason::Shutdown)).unzip();
        self.attempts.values_mut().for_each(|attempt| attempt.expire(now, handling_until, &self.config));
        let mut commands = Vec::new();
        match input {
            Input::Tick => {}
            Input::Changed => self.lease_by(Some(now)),
            Input::ShutdownRequested => self.drain(now),
            Input::Abandoned => self.abandon(now),
            Input::Called { delivery, call } => commands.extend(self.advance(delivery, now, |attempt, config| attempt.call(call, ending, now, config))),
            Input::Recorded { delivery, request, answer } => commands.extend(self.advance(delivery, now, |attempt, config| attempt.recorded(request, answer, now, config))),
            Input::Leased(leased) => self.leased(leased, now),
            Input::Updated { changes, result: Ok(statuses) } => commands.extend(self.updated(changes, statuses, now)),
            Input::Updated { changes, result: Err(failure) } => commands.extend(self.update_failed(&changes, failure, now)),
            Input::Scheduled { schedule, result } => self.scheduled(schedule, result, now, wall),
        }
        let is_ready = slots.is_some_and(|count| self.failure.is_some() || count > 0 && self.attempts.values().any(Attempt::is_unread));
        commands.extend(self.update(now));
        commands.extend(is_ready.then_some(Command::Ready));
        commands.extend(self.request_leases(now, slots.filter(|_| !is_ready)));
        commands.extend(self.cursors.iter_mut().enumerate().filter(|_| self.shutdown.is_none()).filter_map(|(schedule, cursor)| cursor.enqueue(schedule, now)));
        (commands, self.next(now))
    }

    fn next(&mut self, now: Instant) -> ControlFlow<Result<(), JobsError>, Option<Instant>> {
        let submitted = self.leasing.submitted();
        match self.shutdown {
            Some(_) if self.attempts.is_empty() && submitted.is_none() => ControlFlow::Break(self.failure.take().map_or(Ok(()), Err)),
            Some(Shutdown { until, .. }) if until <= now =>
                ControlFlow::Break(Err(JobsError::IncompleteShutdown { leases: self.attempts.values().map(|attempt| attempt.lease).collect(), unconfirmed: submitted.unwrap_or_default().to_vec() })),
            shutdown => {
                let updates = self.attempts.values().filter(|_| !self.is_updating).map(|attempt| attempt.next_update);
                let handlers = self.attempts.values().flat_map(|attempt| attempt.deadlines(&self.config));
                let ends = shutdown.into_iter().flat_map(|shutdown| [shutdown.handling_until, shutdown.until]);
                let times = iter::chain(self.next_lease, self.cursors.iter().filter_map(|cursor| cursor.next)).chain(updates).chain(handlers).chain(ends);
                ControlFlow::Continue(times.filter(|at| *at > now).min())
            }
        }
    }

    pub(super) fn next_event(&mut self, now: Instant, available: Option<NonZero<u16>>) -> Option<Result<(Envelope, watch::Receiver<Option<Cancellation>>), JobsError>> {
        let start = |_| self.attempts.values_mut().filter(|attempt| attempt.is_unread()).find_map(|attempt| attempt.start(now, &self.config));
        self.failure.take().map(Err).or_else(|| available.and_then(start).map(Ok))
    }

    fn fail(&mut self, failure: JobsError) { self.failure = self.failure.take().or((!failure.is_transient()).then_some(failure)); }

    // --- [SHUTDOWN]

    fn drain(&mut self, now: Instant) {
        let handling_until = now + self.config.grace_period.get();
        self.shutdown = Some(Shutdown { handling_until, until: handling_until + self.config.lease.get() });
        self.attempts.values_mut().filter(|attempt| attempt.is_unread()).for_each(|attempt| attempt.give_back(now, &self.config));
    }

    fn abandon(&mut self, now: Instant) {
        let limit = now + self.config.lease.get();
        let first = Shutdown { handling_until: now + self.config.grace_period.get(), until: limit };
        let shutdown = self.shutdown.map_or(first, |shutdown| Shutdown { until: shutdown.until.min(limit), ..shutdown });
        self.shutdown = Some(shutdown);
        self.attempts.values_mut().for_each(|attempt| attempt.give_back(now.min(shutdown.handling_until), &self.config));
    }

    pub(super) fn draining(&self) -> Option<Draining> {
        let Shutdown { handling_until, until } = self.shutdown?;
        let jobs = |running| self.attempts.values().filter(|attempt| attempt.is_running() == running).map(|attempt| attempt.lease.id).collect();
        Some(Draining { handling: jobs(true), settling: jobs(false), leasing: self.leasing.submitted().is_some(), handling_until: handling_until.min(until), shutdown_until: until })
    }

    // --- [ATTEMPTS]

    fn advance(&mut self, delivery: Uuid, now: Instant, step: impl FnOnce(&mut Attempt, &WorkerConfig) -> ControlFlow<Vec<Command>, Vec<Command>>) -> Vec<Command> {
        let Entry::Occupied(mut attempt) = self.attempts.entry(delivery) else { return Vec::new() };
        match step(attempt.get_mut(), &self.config) {
            ControlFlow::Continue(commands) => commands,
            ControlFlow::Break(commands) => {
                let next = attempt.remove().next_lease(now);
                self.lease_by(next);
                commands
            }
        }
    }

    fn end(&mut self, lease: Lease, refusal: Option<JobsError>, now: Instant) -> Option<Command> {
        let attempt = self.attempts.remove(&lease.delivery)?;
        self.lease_by(attempt.next_lease(now));
        attempt.end(refusal, now, &self.config)
    }

    // --- [LEASES]

    fn lease_by(&mut self, due: Option<Instant>) { self.next_lease = self.next_lease.into_iter().chain(due).min(); }

    fn request_leases(&mut self, now: Instant, slots: Option<u16>) -> Option<Command> {
        self.next_lease.filter(|at| *at <= now)?;
        let request = match &self.leasing {
            Leasing::Asked { .. } => return None,
            Leasing::Unanswered(request) => Arc::clone(request),
            Leasing::Idle => Arc::new(LeaseRequest::new(NonZero::new(slots?).filter(|_| self.shutdown.is_none())?)),
        };
        (self.leasing, self.next_lease) = (Leasing::Asked { request: Arc::clone(&request), at: now }, None);
        Some(Command::Lease(request))
    }

    fn leased(&mut self, leased: Result<Leased, JobsError>, now: Instant) {
        let Leasing::Asked { request, at } = mem::replace(&mut self.leasing, Leasing::Idle) else { return };
        match leased {
            Ok(Leased { envelopes, next_visible }) => {
                let renewal = self.config.lease.get() / 2;
                let present = self.config.version.as_ref().map(|_| now + renewal);
                self.lease_by(envelopes.first().map(|_| now).or_else(|| next_visible.into_iter().chain(present).min()));
                self.attempts.extend(envelopes.into_iter().map(|envelope| (envelope.lease.delivery, Attempt::new(envelope, at + renewal, now, &self.config))));
                self.attempts.values_mut().filter(|attempt| self.shutdown.is_some() && attempt.is_unread()).for_each(|attempt| attempt.give_back(now, &self.config));
            }
            Err(failure) => {
                let is_unanswered = failure.is_transient() && request.submitted().is_some();
                self.leasing = if is_unanswered { Leasing::Unanswered(request) } else { Leasing::Idle };
                self.next_lease = Some(now + self.config.retry_interval());
                self.fail(failure);
            }
        }
    }

    // --- [UPDATES]

    fn update(&mut self, now: Instant) -> Option<Command> {
        let renewal = now + self.config.lease.get() / 2;
        let due = self.attempts.values_mut().filter(|attempt| !self.is_updating && attempt.next_update <= now).sorted_by_key(|attempt| attempt.next_update);
        let changes = due.take(self.batch).map(|attempt| attempt.update(renewal)).collect::<Vec<_>>();
        self.is_updating |= !changes.is_empty();
        (!changes.is_empty()).then_some(Command::Update(changes))
    }

    fn updated(&mut self, changes: Vec<(Lease, DeliveryChange)>, statuses: Vec<LeaseStatus>, now: Instant) -> Vec<Command> {
        (self.is_updating, self.batch) = (false, self.batch.saturating_mul(2));
        let answers = iter::zip(changes, statuses).filter_map(|((lease, change), status)| match status {
            #[cfg(feature = "postgres")]
            LeaseStatus::Busy => {
                self.attempts.get_mut(&lease.delivery)?.postpone(now, &self.config);
                None
            }
            LeaseStatus::Applied if change == DeliveryChange::Renew => None,
            LeaseStatus::Applied => self.end(lease, None, now),
            LeaseStatus::Diverged => self.end(lease, Some(JobsError::UnreadSteps { id: lease.id }), now),
            LeaseStatus::Lost => self.end(lease, Some(lease.lost()), now),
        });
        answers.collect()
    }

    fn update_failed(&mut self, changes: &[(Lease, DeliveryChange)], failure: JobsError, now: Instant) -> Option<Command> {
        (self.is_updating, self.batch) = (false, changes.len().div_ceil(2));
        match (failure.is_transient(), changes) {
            (false, [(lease, _)]) => {
                let is_awaited = self.attempts.get(&lease.delivery).is_some_and(Attempt::is_awaited);
                (!is_awaited).then(|| self.fail(failure.clone()));
                self.end(*lease, Some(failure), now)
            }
            (is_transient, changes) => {
                let next = if is_transient { now + self.config.retry_interval() } else { now };
                changes.iter().for_each(|(lease, _)| _ = self.attempts.entry(lease.delivery).and_modify(|attempt| attempt.next_update = next));
                None
            }
        }
    }

    // --- [CALENDAR]

    fn scheduled(&mut self, schedule: usize, result: Result<ScheduleState, JobsError>, now: Instant, wall: Timestamp) {
        let Some(cursor) = self.cursors.get_mut(schedule) else { return };
        match result {
            Ok(state) => {
                let ahead = state.clock.duration_since(wall);
                if schedule == 0 && cursor.opened.is_none() && ahead.abs() > SignedDuration::from_mins(1) {
                    tracing::warn!(ahead = %format_args!("{ahead:#}"), "Clock of the job store differs from the clock of this machine, schedules follow the store");
                }
                cursor.advance(state, now);
                self.lease_by(Some(now));
            }
            Err(failure) => {
                cursor.next = Some(now + self.config.retry_interval());
                self.fail(failure);
            }
        }
    }
}
