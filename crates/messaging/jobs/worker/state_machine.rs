use core::{iter, num::NonZero, ops::ControlFlow, time::Duration};
use std::{collections::BTreeMap, sync::Arc};

use itertools::Itertools;
use tokio::time::Instant;
use uuid::Uuid;

use super::{Command, Input, Link, attempt::Attempt, delivery::Delivery};
use crate::configuration::WorkerConfig;
use crate::errors::JobsError;
use crate::job::Lease;
use crate::store::{DeliveryChange, Draining, LeaseRequest, LeaseStatus, Leased, WorkerActivity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct WorkerState {
    config: Arc<WorkerConfig>,
    next_lease: Option<Instant>,
    leasing: Option<Arc<LeaseRequest>> = None,
    attempts: BTreeMap<Uuid, Attempt> = BTreeMap::new(),
    batch: usize = usize::MAX,
    is_updating: bool = false,
    pub(super) offered: Option<u16> = None,
    slots: u16 = 0,
    settled: u64 = 0,
    handled: Duration = Duration::ZERO,
    draining: Option<Draining> = None,
    failure: Option<JobsError> = None,
}

impl WorkerState {
    pub(super) const fn new(config: Arc<WorkerConfig>, now: Instant) -> Self { Self { config, next_lease: Some(now), .. } }

    pub(super) fn step(&mut self, input: Input, now: Instant) -> (Vec<Command>, ControlFlow<Result<(), JobsError>, Option<Instant>>) {
        match input {
            Input::Tick => {}
            Input::Changed => self.lease_by(Some(now)),
            Input::ShutdownRequested => self.drain(now + self.config.grace_period.get()),
            Input::Abandoned => self.drain(now),
            Input::Called { delivery, call } => _ = self.attempts.entry(delivery).and_modify(|attempt| attempt.call(call, now, &self.config)),
            Input::Recorded { delivery, request, record } => _ = self.attempts.entry(delivery).and_modify(|attempt| attempt.recorded(request, record, now, &self.config)),
            Input::Leased { asked, result } => self.leased(result, asked + self.config.lease.get() / 2, now),
            Input::Updated { changes, result: Ok(statuses) } => self.updated(&changes, statuses, now),
            Input::Updated { changes, result: Err(failure) } => self.update_failed(&changes, failure, now),
            Input::Failed(failure) => self.fail(failure),
        }
        let mut commands = self.attempts.values_mut().flat_map(Attempt::turns).collect::<Vec<_>>();
        self.attempts.values_mut().for_each(|attempt| attempt.expire(now, self.draining, &self.config));
        self.remove_ended(now);
        let running = u16::try_from(self.attempts.values().filter_map(Attempt::started).count()).unwrap_or(u16::MAX);
        self.slots = self.offered.map_or(self.slots, |free| free.saturating_add(running));
        let is_ready = self.offered.is_some_and(|free| self.failure.is_some() || free > 0 && self.attempts.values().any(|attempt| attempt.is_ready(now)));
        commands.extend(self.update(now));
        commands.extend(is_ready.then_some(Command::Ready));
        commands.extend(self.request_leases(now, self.offered.filter(|_| !is_ready)));
        (commands, self.next(now))
    }

    pub(super) fn next_event(&mut self, now: Instant, is_accepting: bool, link: &Arc<Link>) -> Option<Result<Delivery<'static>, JobsError>> {
        let mut ready = self.attempts.values_mut().filter(|attempt| is_accepting && attempt.is_ready(now));
        let event = self.failure.take().map(Err).or_else(|| ready.find_map(|attempt| attempt.start(now, &self.config, link)).map(Ok));
        self.offered = self.offered.filter(|_| event.is_none());
        event
    }

    fn next(&mut self, now: Instant) -> ControlFlow<Result<(), JobsError>, Option<Instant>> {
        let submitted = self.submitted();
        match self.draining {
            Some(_) if self.attempts.is_empty() && submitted.is_none() => ControlFlow::Break(self.failure.take().map_or(Ok(()), Err)),
            Some(Draining { until, .. }) if until <= now =>
                ControlFlow::Break(Err(JobsError::IncompleteShutdown { leases: self.attempts.values().map(|attempt| attempt.lease).collect(), unconfirmed: submitted.unwrap_or_default().to_vec() })),
            draining => {
                let updates = self.attempts.values().filter(|_| !self.is_updating).filter_map(Attempt::next_update);
                let limits = self.attempts.values().flat_map(Attempt::limits);
                let times = iter::chain(self.next_lease, updates).chain(limits).chain(draining.map(|draining| draining.until));
                ControlFlow::Continue(times.filter(|at| *at > now).min())
            }
        }
    }

    fn fail(&mut self, failure: JobsError) { self.failure = self.failure.take().or((!failure.is_transient()).then_some(failure)); }

    fn drain(&mut self, handling_until: Instant) {
        let draining = Draining { handling_until, until: handling_until + self.config.lease.get() };
        self.draining = iter::chain(self.draining, [draining]).min();
    }

    // --- [ATTEMPTS]

    pub(super) fn activity(&self) -> WorkerActivity {
        WorkerActivity {
            slots: self.slots,
            settled: self.settled,
            handled: self.handled + self.attempts.values().map(|attempt| attempt.handled).sum::<Duration>(),
            handling: self.attempts.values().filter_map(|attempt| Some((attempt.lease.id, attempt.started()?))).collect(),
            settling: self.attempts.values().filter(|attempt| attempt.is_settling()).map(|attempt| attempt.lease.id).collect(),
            is_leasing: self.submitted().is_some(),
            draining: self.draining,
        }
    }

    fn remove_ended(&mut self, now: Instant) {
        let ended = self.attempts.extract_if(.., |_, attempt| attempt.is_over()).map(|(_, attempt)| attempt).collect::<Vec<_>>();
        self.handled += ended.iter().map(|attempt| attempt.handled).sum::<Duration>();
        self.settled += ended.iter().map(|attempt| u64::from(attempt.is_recorded())).sum::<u64>();
        self.lease_by(ended.iter().filter_map(|attempt| attempt.next_lease(now)).min());
    }

    // --- [LEASES]

    fn lease_by(&mut self, due: Option<Instant>) { self.next_lease = self.next_lease.into_iter().chain(due).min(); }

    fn submitted(&self) -> Option<&[Uuid]> { self.leasing.as_deref().and_then(LeaseRequest::submitted) }

    fn request_leases(&mut self, now: Instant, slots: Option<u16>) -> Option<Command> {
        self.next_lease.filter(|at| *at <= now && self.leasing.is_none() && self.draining.is_none())?;
        let request = Arc::new(LeaseRequest::new(NonZero::new(slots?)?));
        (self.leasing, self.next_lease) = (Some(Arc::clone(&request)), None);
        Some(Command::Lease(request))
    }

    fn leased(&mut self, leased: Result<Leased, JobsError>, renewal: Instant, now: Instant) {
        self.leasing = None;
        match leased {
            Ok(Leased { grants, next_visible }) => {
                self.lease_by(grants.first().map(|_| now).or(next_visible));
                self.attempts.extend(grants.into_iter().map(|grant| (grant.envelope.lease.delivery, Attempt::new(grant, renewal, now, &self.config))));
            }
            Err(failure) => {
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

    fn updated(&mut self, changes: &[(Lease, DeliveryChange)], statuses: Vec<LeaseStatus>, now: Instant) {
        (self.is_updating, self.batch) = (false, self.batch.saturating_mul(2));
        for ((lease, change), status) in iter::zip(changes, statuses) {
            self.attempts.entry(lease.delivery).and_modify(|attempt| attempt.updated(change, status, now, &self.config));
        }
    }

    fn update_failed(&mut self, changes: &[(Lease, DeliveryChange)], failure: JobsError, now: Instant) {
        (self.is_updating, self.batch) = (false, changes.len().div_ceil(2));
        match (failure.is_transient(), changes) {
            (false, [(lease, _)]) => {
                let is_told = self.attempts.get_mut(&lease.delivery).is_some_and(|attempt| attempt.fail(failure.clone(), now, &self.config));
                (!is_told).then(|| self.fail(failure));
            }
            (is_transient, changes) => {
                let next = if is_transient { now + self.config.retry_interval() } else { now };
                changes.iter().for_each(|(lease, _)| _ = self.attempts.entry(lease.delivery).and_modify(|attempt| attempt.update_at = next));
            }
        }
    }
}
