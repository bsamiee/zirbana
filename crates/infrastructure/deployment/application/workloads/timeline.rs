use core::ops::Range;
use core::{iter, mem};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana::schedule::{Overlap, Schedule};
use zirbana_jobs::Cron;

use super::Withdrawal;
use crate::state::invocations::{Calendar, Invocation, Skip, Status, Stop, Timeline, WorkloadRun};
use crate::state::work::registration::{Executable, Registration};

// --- [VALUES] --------------------------------------------------------------------------

const DUE_BATCH: usize = 128;

pub(super) const RETAINED_RUNS: usize = 128;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

pub(super) enum Observed {
    Awaiting,
    Unsupervised,
    Running(Option<Timestamp>),
    Ended(Status),
}

pub(super) enum Next {
    Record(Status),
    Resume,
    Rest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INVOCATIONS]

impl Invocation {
    pub(super) fn next(&self, observed: Observed, now: Timestamp) -> Next {
        let status = match (&self.run.status, observed) {
            (_, Observed::Awaiting) | (Status::Queued | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. }, Observed::Running(_)) => return Next::Rest,
            (_, Observed::Unsupervised) => return Next::Resume,
            (_, Observed::Ended(status)) => status,
            (&Status::Stopping { began, reason }, Observed::Running(since)) => Status::Stopping { began: since.or(began), reason },
            (&(Status::Starting { sent: began } | Status::Running { began }), Observed::Running(since)) => self.running(since.unwrap_or(began), now),
        };
        (status != self.run.status).then_some(status).map_or(Next::Rest, Next::Record)
    }

    fn running(&self, began: Timestamp, now: Timestamp) -> Status {
        let limit = match self.registration.executable {
            Executable::Daemon(_) => self.registration.timeout,
            Executable::Container(_) => None,
        };
        match limit {
            Some(limit) if now.duration_since(began) >= *limit.as_ref() => Status::Stopping { began: Some(began), reason: Stop::Timeout },
            Some(_) | None => Status::Running { began },
        }
    }

    pub(super) const fn withdrawn(&self) -> Option<Status> {
        match self.run.status {
            Status::Stopping { reason: Stop::Removed, .. } => Some(Status::Skipped { reason: Skip::Removed }),
            Status::Stopping { reason: Stop::Recovery, .. } => Some(Status::Skipped { reason: Skip::Recovery }),
            Status::Stopping { reason: Stop::Timeout, .. }
            | Status::Queued
            | Status::Starting { .. }
            | Status::Running { .. }
            | Status::Exited { .. }
            | Status::Skipped { .. }
            | Status::Unknown { .. } => None,
        }
    }

    fn lost(&self) -> Status {
        match self.run.status {
            Status::Queued => Status::Skipped { reason: Skip::Removed },
            Status::Starting { .. } | Status::Running { .. } | Status::Stopping { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } =>
                Status::Unknown { reason: "the place it was sent to is no longer recorded".to_owned(), output: None },
        }
    }

    pub(super) const fn is_overdue(&self) -> bool { matches!(self.run.status, Status::Stopping { reason: Stop::Timeout, .. }) }

    fn is_registered(&self, current: Option<&Registration>) -> bool { current.is_some_and(|current| self.run.due.is_none() || self.registration.registered == current.registered) }
}

// --- [CALENDARS]

impl Calendar {
    const fn new(registered: Timestamp) -> Self { Self { registered, through: registered, occupied: Vec::new() } }

    fn occupy(&mut self, cron: &Cron, interval: Range<Timestamp>) {
        let is_open = cron.preceding(interval.end).is_some_and(|at| at > self.through && interval.contains(&at));
        self.occupied.extend(is_open.then_some(interval));
    }

    fn advance(&mut self, through: Timestamp) {
        self.through = through;
        self.occupied.retain(|interval| interval.end > through);
    }
}

// --- [TIMELINES]

impl Timeline {
    pub(super) const fn is_used(&self) -> bool { self.calendar.is_some() || !self.runs.is_empty() }

    pub(super) fn take_receipts(&mut self) -> Vec<WorkloadRun> { mem::take(&mut self.receipts) }

    pub(super) fn pending(&self) -> impl Iterator<Item = &Invocation> { self.runs.values().filter(|invocation| invocation.run.status.is_pending()) }

    pub(super) fn queued(&self) -> impl Iterator<Item = &Invocation> { self.pending().filter(|invocation| matches!(invocation.run.status, Status::Queued)) }

    pub(super) fn on_hosts(&self) -> impl Iterator<Item = &Invocation> { self.runs.values().filter(|invocation| !matches!(invocation.run.status, Status::Queued)) }

    pub(super) fn dispatchable(&self) -> impl Iterator<Item = &Invocation> {
        let is_free = self.queued().count() == self.pending().count();
        let ordered = self.queued().sorted_unstable_by_key(|invocation| invocation.run.chronology()).enumerate();
        ordered.filter(move |(place, invocation)| invocation.registration.overlap() == Overlap::Allow || is_free && *place == 0).map(|(_, invocation)| invocation)
    }

    pub(super) fn needs_claim(&self, current: Option<&Registration>, waits: impl Fn(&Registration) -> bool) -> bool {
        let has_calendar = current.is_some_and(|registration| registration.schedule.is_some());
        let is_settled = |invocation: &Invocation| match invocation.run.status {
            Status::Queued => invocation.is_registered(current),
            Status::Starting { .. } | Status::Running { .. } => true,
            Status::Stopping { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => false,
        };
        self.calendar.is_some() && !has_calendar || !self.runs.values().all(is_settled) || self.dispatchable().any(|invocation| !waits(&invocation.registration))
    }

    // --- [CALENDAR]

    fn through(&self, registration: &Registration) -> Timestamp {
        self.calendar.as_ref().filter(|calendar| calendar.registered == registration.registered).map_or(registration.registered, |calendar| calendar.through)
    }

    pub(super) fn is_due(&self, registration: &Registration, now: Timestamp) -> bool {
        registration.schedule.as_ref().and_then(|schedule| schedule.cron.following(self.through(registration))).is_some_and(|at| at <= now)
    }

    pub(super) fn schedule(&mut self, workload: &Address, registration: &Registration, now: Timestamp) {
        let Some(Schedule { cron, missed, .. }) = &registration.schedule else { return };
        let through = self.through(registration);
        let run = |at, status| WorkloadRun { id: Uuid::now_v7(), workload: workload.clone(), target: registration.target.clone(), requested: now, due: Some(at), status };
        let due = cron.due(*missed, Some(through), now - SignedDuration::from_mins(1), now).take(DUE_BATCH).collect::<Vec<_>>();
        let passed = due.first().map_or_else(|| cron.newest(now), |first| cron.preceding(*first));
        let passed = iter::successors(passed, |at| cron.preceding(*at)).take_while(|at| *at > through).take(RETAINED_RUNS).collect::<Vec<_>>();
        let latest = due.last().or_else(|| passed.first()).copied().unwrap_or(through);
        self.calendar = self.calendar.take().filter(|calendar| calendar.registered == registration.registered).or_else(|| Some(Calendar::new(registration.registered)));
        self.receipts.extend(passed.into_iter().map(|at| run(at, Status::Skipped { reason: Skip::Missed })));
        due.into_iter().for_each(|at| drop(self.enqueue(registration, run(at, Status::Queued))));
        self.calendar.iter_mut().for_each(|calendar| calendar.advance(latest));
    }

    // --- [QUEUE]

    pub(super) fn request(&mut self, workload: &Address, registration: &Registration, id: Uuid, now: Timestamp) -> WorkloadRun {
        self.enqueue(registration, WorkloadRun { id, workload: workload.clone(), target: registration.target.clone(), requested: now, due: None, status: Status::Queued })
    }

    fn enqueue(&mut self, registration: &Registration, run: WorkloadRun) -> WorkloadRun {
        let is_occupied =
            |at: &Timestamp| self.calendar.iter().filter(|calendar| calendar.registered == registration.registered).flat_map(|calendar| &calendar.occupied).any(|interval| interval.contains(at));
        if registration.overlap() == Overlap::Skip && (self.pending().next().is_some() || run.due.as_ref().is_some_and(is_occupied)) {
            let skipped = WorkloadRun { status: Status::Skipped { reason: Skip::Overlap }, ..run };
            self.receipts.push(skipped.clone());
            skipped
        } else {
            self.runs.insert(run.id, Invocation { run: run.clone(), attempt: Uuid::new_v4(), container: None, registration: registration.clone() });
            run
        }
    }

    // --- [TRANSITIONS]

    pub(super) fn record(&mut self, id: Uuid, status: Status) {
        let Some(Invocation { run, registration, .. }) = self.runs.get_mut(&id) else { return };
        run.status = status;
        if run.status.is_pending() {
            return;
        }
        if let (Status::Exited { ended, .. }, Some(schedule)) = (&run.status, &registration.schedule) {
            let calendar = self.calendar.get_or_insert_with(|| Calendar::new(registration.registered));
            if calendar.registered == registration.registered {
                calendar.occupy(&schedule.cron, run.due.unwrap_or(run.requested)..*ended);
            }
        }
        self.receipts.push(run.clone());
        run.status = run.status.without_output();
    }

    pub(super) fn created(&mut self, id: Uuid, container: String) {
        if let Some(invocation) = self.runs.get_mut(&id) {
            invocation.container = Some(container);
        }
    }

    fn transition(&mut self, next: impl Fn(&Invocation) -> Option<Status>) {
        let changed = self.pending().filter_map(|invocation| Some((invocation.run.id, next(invocation)?))).collect::<Vec<_>>();
        changed.into_iter().for_each(|(id, status)| self.record(id, status));
    }

    pub(super) fn reconcile(&mut self, current: Option<&Registration>) {
        let is_obsolete = |invocation: &Invocation| matches!(invocation.run.status, Status::Queued) && !invocation.is_registered(current);
        self.transition(|invocation| is_obsolete(invocation).then_some(Status::Skipped { reason: Skip::Removed }));
        self.calendar.take_if(|_| current.is_none_or(|registration| registration.schedule.is_none()));
    }

    pub(super) fn abandon(&mut self, is_lost: impl Fn(&Registration) -> bool) {
        self.transition(|invocation| is_lost(&invocation.registration).then(|| invocation.lost()));
        self.runs.retain(|_, invocation| !is_lost(&invocation.registration));
    }

    pub(super) fn withdraw(&mut self, withdrawal: Withdrawal) {
        self.transition(|invocation| match invocation.run.status {
            Status::Queued => Some(Status::Skipped { reason: withdrawal.into() }),
            Status::Starting { .. } => Some(Status::Stopping { began: None, reason: withdrawal.into() }),
            Status::Running { began } => Some(Status::Stopping { began: Some(began), reason: withdrawal.into() }),
            Status::Stopping { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => None,
        });
        self.calendar.take_if(|_| withdrawal == Withdrawal::Removed);
    }
}
