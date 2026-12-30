use core::{iter, mem, num::NonZero, ops::ControlFlow, time::Duration};
use std::{collections::BTreeMap, sync::Arc};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use super::{Command, Input, Revocation, attempt::Attempt};
use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::{CancellationReason, Envelope, Lease};
use crate::schedule::Schedule;
use crate::store::{DeliveryChange, Draining, LeaseRequest, LeaseStatus, Leased, ScheduleState, WorkerActivity};

// --- [TYPES] ---------------------------------------------------------------------------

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
        let next = cron.due(*missed, last, opened, clock).next().or_else(|| cron.following(clock));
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
    slots: u16 = 0,
    settled: u64 = 0,
    handled: Duration = Duration::ZERO,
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
        let (handling_until, drain) = self.shutdown.map(|shutdown| (shutdown.handling_until, CancellationReason::Shutdown)).unzip();
        self.attempts.values_mut().for_each(|attempt| attempt.expire(now, handling_until, &self.config));
        let mut commands = Vec::new();
        match input {
            Input::Tick => {}
            Input::Changed => self.lease_by(Some(now)),
            Input::ShutdownRequested => self.drain(now),
            Input::Abandoned => self.abandon(now),
            Input::Called { delivery, call } => commands.extend(self.attempts.get_mut(&delivery).map_or_default(|attempt| attempt.call(call, drain, now, &self.config))),
            Input::Recorded { delivery, request, record } => commands.extend(self.attempts.get_mut(&delivery).map_or_default(|attempt| attempt.recorded(request, record, drain, now, &self.config))),
            Input::Leased(leased) => self.leased(leased, now),
            Input::Updated { changes, result: Ok(statuses) } => commands.extend(self.updated(changes, statuses, now)),
            Input::Updated { changes, result: Err(failure) } => commands.extend(self.update_failed(&changes, failure, now)),
            Input::Scheduled { schedule, result } => self.scheduled(schedule, result, now, wall),
        }
        self.remove_ended(now);
        let is_ready = slots.is_some_and(|count| self.failure.is_some() || count > 0 && self.attempts.values().any(|attempt| attempt.is_ready(now)));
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
                let updates = self.attempts.values().filter(|_| !self.is_updating).filter_map(Attempt::next_update);
                let limits = self.attempts.values().flat_map(Attempt::limits);
                let ends = shutdown.into_iter().flat_map(|shutdown| [shutdown.handling_until, shutdown.until]);
                let times = iter::chain(self.next_lease, self.cursors.iter().filter_map(|cursor| cursor.next)).chain(updates).chain(limits).chain(ends);
                ControlFlow::Continue(times.filter(|at| *at > now).min())
            }
        }
    }

    pub(super) fn next_event(&mut self, now: Instant, available: Option<NonZero<u16>>) -> Option<Result<(Envelope, watch::Receiver<Option<Revocation>>), JobsError>> {
        let start = |_| self.attempts.values_mut().filter(|attempt| attempt.is_ready(now)).find_map(|attempt| attempt.start(now, &self.config));
        self.failure.take().map(Err).or_else(|| available.and_then(start).map(Ok))
    }

    pub(super) fn offer(&mut self, free: u16) { self.slots = free.saturating_add(u16::try_from(self.attempts.values().filter_map(Attempt::started).count()).unwrap_or(u16::MAX)); }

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

    // --- [ATTEMPTS]

    fn remove_ended(&mut self, now: Instant) {
        let ended = self.attempts.extract_if(.., |_, attempt| attempt.is_over()).map(|(_, attempt)| attempt).collect::<Vec<_>>();
        self.handled += ended.iter().map(|attempt| attempt.handled).sum::<Duration>();
        self.settled += ended.iter().map(|attempt| u64::from(attempt.is_recorded())).sum::<u64>();
        self.lease_by(ended.iter().filter_map(|attempt| attempt.next_lease(now)).min());
    }

    pub(super) fn activity(&self) -> WorkerActivity {
        WorkerActivity {
            slots: self.slots,
            settled: self.settled,
            handled: self.handled + self.attempts.values().map(|attempt| attempt.handled).sum::<Duration>(),
            handling: self.attempts.values().filter_map(|attempt| Some((attempt.lease.id, attempt.started()?))).collect(),
            settling: self.attempts.values().filter(|attempt| attempt.is_settling()).map(|attempt| attempt.lease.id).collect(),
            is_leasing: self.leasing.submitted().is_some(),
            draining: self.shutdown.map(|Shutdown { handling_until, until }| Draining { handling_until: handling_until.min(until), until }),
        }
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
            Ok(Leased { grants, next_visible }) => {
                let renewal = self.config.lease.get() / 2;
                self.lease_by(grants.first().map(|_| now).or(next_visible));
                self.attempts.extend(grants.into_iter().map(|grant| (grant.envelope.lease.delivery, Attempt::new(grant, at + renewal, now, &self.config))));
                self.attempts.values_mut().filter(|attempt| attempt.is_unread() && (self.shutdown.is_some() || !attempt.is_ready(now))).for_each(|attempt| attempt.give_back(now, &self.config));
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
        let due = self.attempts.values_mut().filter(|attempt| !self.is_updating && attempt.next_update().is_some_and(|at| at <= now)).sorted_by_key(|attempt| attempt.next_update());
        let changes = due.take(self.batch).map(|attempt| attempt.update(renewal)).collect::<Vec<_>>();
        self.is_updating |= !changes.is_empty();
        (!changes.is_empty()).then_some(Command::Update(changes))
    }

    fn updated(&mut self, changes: Vec<(Lease, DeliveryChange)>, statuses: Vec<LeaseStatus>, now: Instant) -> Vec<Command> {
        (self.is_updating, self.batch) = (false, self.batch.saturating_mul(2));
        let answers = iter::zip(changes, statuses).filter_map(|((lease, change), status)| {
            let attempt = self.attempts.get_mut(&lease.delivery)?;
            match (status, change) {
                (LeaseStatus::Busy, _) => attempt.postpone(now, &self.config),
                (LeaseStatus::Applied, DeliveryChange::Renew) => attempt.renewed(),
                (LeaseStatus::Applied, _) => return attempt.applied(None),
                (LeaseStatus::Diverged, _) => return attempt.applied(Some(JobsError::UnreadSteps { id: lease.id })),
                (LeaseStatus::Lost, _) => return attempt.lost(lease.lost(), now, &self.config),
            }
            None
        });
        answers.collect()
    }

    fn update_failed(&mut self, changes: &[(Lease, DeliveryChange)], failure: JobsError, now: Instant) -> Option<Command> {
        (self.is_updating, self.batch) = (false, changes.len().div_ceil(2));
        match (failure.is_transient(), changes) {
            (false, [(lease, _)]) => {
                let answer = self.attempts.get_mut(&lease.delivery).and_then(|attempt| attempt.lost(failure.clone(), now, &self.config));
                answer.is_none().then(|| self.fail(failure));
                answer
            }
            (is_transient, changes) => {
                let next = if is_transient { now + self.config.retry_interval() } else { now };
                changes.iter().for_each(|(lease, _)| _ = self.attempts.entry(lease.delivery).and_modify(|attempt| attempt.update_again(next)));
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
