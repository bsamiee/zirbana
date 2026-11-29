use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;

use croner::Direction;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

use crate::error::WorkerError;
use crate::messages::{Outcome, Retry, Shutdown, Time};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Cause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Wait,
    Cancel,
    End,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const LEASE: Duration = Duration::from_secs(30);
const HALF: u64 = LEASE.as_secs() / 2;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Removed,
    Delayed(Duration),
    Dead(Cause),
}

#[derive(Debug, Clone)]
pub struct Cron(Box<croner::Cron>);

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (count, holed) = s.split_whitespace().fold((0, false), |(count, holed), field| (count + 1, holed || field.split(',').any(str::is_empty)));
        (count == 5).ok_or_else(|| WorkerError::Fields { expression: s.to_owned(), count })?;
        (!holed).ok_or_else(|| WorkerError::Element { expression: s.to_owned() })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = s.parse::<croner::Cron>().map_err(refused)?;
        schedule.find_next_occurrence(&const { DateTime::constant(2000, 1, 1, 0, 0, 0, 0) }, true).map(|_| Self(Box::new(schedule))).map_err(refused)
    }
}

#[derive(Debug)]
pub(crate) enum Step {
    Release(Vec<(String, String, NonZero<u32>)>),
    End,
}

#[derive(Debug, Clone, Copy)]
enum Handler {
    Running { renewals: u64 },
    Answered { renewals: u64 },
    Cancelled,
}

impl Handler {
    const fn answered(self) -> Self {
        match self {
            Self::Running { renewals } | Self::Answered { renewals } => Self::Answered { renewals },
            Self::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Stopping {
    Grace { began: Timestamp, grace: Duration },
    Ended,
}

#[derive(Debug)]
pub(crate) struct Lease {
    pub(crate) delivery: String,
    pub(crate) attempt: NonZero<u32>,
    since: Timestamp,
    ends: Duration,
    handler: Handler,
}

#[derive(Debug, Default)]
pub(crate) struct Leases {
    timeout: Option<Duration>,
    held: BTreeMap<String, Lease>,
    stopping: Option<Stopping>,
}

impl Leases {
    // --- [HOLDING]

    pub(crate) fn new(timeout: Option<Time>) -> Self { Self { timeout: timeout.map(Time::get), held: BTreeMap::new(), stopping: None } }

    pub(crate) fn hand(&mut self, id: String, delivery: String, attempt: NonZero<u32>, now: Timestamp) {
        self.held.insert(id, Lease { delivery, attempt, since: now, ends: LEASE, handler: Handler::Running { renewals: 0 } });
    }

    pub(crate) fn answered(&mut self, id: &str, delivery: &str) -> Option<NonZero<u32>> {
        let lease = self.held.get_mut(id).filter(|held| held.delivery == delivery)?;
        lease.handler = lease.handler.answered();
        Some(lease.attempt)
    }

    pub(crate) fn holds(&self, id: &str, delivery: &str) -> bool { self.held.get(id).is_some_and(|lease| lease.delivery == delivery) }

    pub(crate) fn take(&mut self, id: &str, delivery: &str) {
        if self.holds(id, delivery) {
            self.held.remove(id);
        }
    }

    // --- [RENEWING]

    pub(crate) fn timed_out(&mut self, now: Timestamp) -> Vec<String> {
        let Some(timeout) = self.timeout else { return Vec::new() };
        let running = self.held.iter_mut().filter(|(_, lease)| matches!(lease.handler, Handler::Running { renewals: _ }));
        let timed = running.filter(|(_, lease)| left(now, lease.since, timeout).is_none());
        timed
            .map(|(id, lease)| {
                lease.handler = Handler::Cancelled;
                id.clone()
            })
            .collect()
    }

    pub(crate) fn renewing(&self, now: Timestamp) -> Vec<(String, String, u64)> {
        let (last, closed) = (most(self.timeout), self.closed(now));
        let owed = self.held.iter().filter_map(|(id, lease)| {
            let due = (passed(now, lease.since).as_secs() / HALF).min(last);
            let made = match lease.handler {
                Handler::Running { renewals } => Some(renewals),
                Handler::Answered { renewals } if !closed => Some(renewals),
                Handler::Answered { renewals: _ } | Handler::Cancelled => None,
            };
            made.filter(|count| *count < due).map(|_| (id.clone(), lease.delivery.clone(), due))
        });
        owed.collect()
    }

    pub(crate) fn renewed(&mut self, id: &str, made: u64, at: Timestamp) {
        if let Some(lease) = self.held.get_mut(id) {
            lease.ends = lease.ends.max(passed(at, lease.since).saturating_add(LEASE));
            lease.handler = match lease.handler {
                Handler::Running { renewals: _ } => Handler::Running { renewals: made },
                Handler::Answered { renewals: _ } => Handler::Answered { renewals: made },
                Handler::Cancelled => Handler::Cancelled,
            };
        }
    }

    pub(crate) fn lapsed(&mut self, now: Timestamp) -> impl Iterator<Item = (String, Lease)> {
        let timeout = self.timeout;
        self.held.extract_if(.., move |_, lease| match lease.handler {
            Handler::Cancelled => end(timeout, lease).is_some_and(|length| left(now, lease.since, length).is_none()),
            Handler::Answered { renewals: _ } => left(now, lease.since, lease.ends).is_none(),
            Handler::Running { renewals: _ } => false,
        })
    }

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> {
        let (last, closed) = (most(self.timeout), self.closed(now));
        let renewal = |renewals: u64| renewals.checked_add(1).filter(|coming| *coming <= last).map(|coming| Duration::from_secs(coming * HALF));
        let leases = self.held.values().flat_map(|lease| {
            let offsets = match lease.handler {
                Handler::Running { renewals } => [self.timeout, renewal(renewals)],
                Handler::Answered { renewals } => [Some(lease.ends), renewal(renewals).filter(|_| !closed)],
                Handler::Cancelled => [end(self.timeout, lease), None],
            };
            offsets.map(move |offset| offset.and_then(move |length| left(now, lease.since, length)))
        });
        let grace = match self.stopping {
            Some(Stopping::Grace { began, grace }) => left(now, began, grace),
            Some(Stopping::Ended) | None => None,
        };
        iter::chain(leases.flatten(), grace).min()
    }

    fn closed(&self, now: Timestamp) -> bool {
        match self.stopping {
            Some(Stopping::Grace { began, grace }) => left(now, began, grace).is_none(),
            Some(Stopping::Ended) => true,
            None => false,
        }
    }

    // --- [STOPPING]

    pub(crate) const fn stopping(&self) -> bool { self.stopping.is_some() }

    pub(crate) fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.stopping.get_or_insert_with(|| Stopping::Grace { began: now, grace: asked.grace.get() }); }

    pub(crate) fn stop(&mut self, now: Timestamp) -> Option<Step> {
        let Some(Stopping::Grace { began, grace }) = self.stopping else { return None };
        let runs = self.held.values().any(|lease| matches!(lease.handler, Handler::Running { renewals: _ }));
        let owed = self.held.values().filter(|lease| matches!(lease.handler, Handler::Answered { renewals: _ })).count();
        match shutdown(grace, passed(now, began), runs, owed) {
            Ending::Wait => None,
            Ending::Cancel => {
                let running = self.held.iter_mut().filter(|(_, lease)| matches!(lease.handler, Handler::Running { renewals: _ }));
                let released = running.map(|(id, lease)| {
                    lease.handler = lease.handler.answered();
                    (id.clone(), lease.delivery.clone(), lease.attempt)
                });
                Some(Step::Release(released.collect()))
            }
            Ending::End => {
                self.stopping = Some(Stopping::Ended);
                Some(Step::End)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    let cap = retry.cap.get();
    let backoff = || 2_u64.checked_pow(attempt.get() - 1).map_or(cap, |seconds| Duration::from_secs(seconds).min(cap));
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Failed => Next::Dead(Cause::Failed),
        Outcome::Diverged => Next::Dead(Cause::Diverged),
        Outcome::Retry { delay: _ } if attempt.get() >= retry.attempts.get() => Next::Dead(Cause::Attempts),
        Outcome::Retry { delay } => Next::Delayed(delay.map_or_else(backoff, Time::get)),
    }
}

pub fn renewals(timeout: Option<Duration>) -> impl DoubleEndedIterator<Item = Duration> { (1..=most(timeout)).map(|renewal| Duration::from_secs(renewal * HALF)) }

#[must_use]
pub const fn shutdown(grace: Duration, elapsed: Duration, running: bool, owed: usize) -> Ending {
    match (running, elapsed.as_nanos() >= grace.as_nanos(), owed) {
        (true, false, _) | (false, _, 1..) => Ending::Wait,
        (true, true, _) => Ending::Cancel,
        (false, _, 0) => Ending::End,
    }
}

#[must_use]
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Option<Timestamp> {
    let shift = const { SignedDuration::from_hours(146_097 * 24) } * i32::from((at.to_zoned_datetime(TimeZone::UTC).year() - 2000).div_euclid(400));
    let moved = (at - shift).to_zoned_datetime(TimeZone::UTC);
    #[expect(clippy::expect_used, reason = "Each 400 years of the UTC calendar repeat the slots of a five-field expression, and its parse found one")]
    let found = match direction {
        Direction::Backward => cron.0.find_previous_occurrence(&moved, true),
        Direction::Forward => cron.0.find_next_occurrence(&moved, false),
    }
    .expect("a slot within 400 years");
    let slot = found.timestamp().as_duration() + shift;
    (Timestamp::MIN.as_duration()..=Timestamp::MAX.as_duration()).contains(&slot).then(|| Timestamp::UNIX_EPOCH + slot)
}

fn left(now: Timestamp, from: Timestamp, offset: Duration) -> Option<Duration> { offset.checked_sub(passed(now, from)).filter(|rest| !rest.is_zero()) }

fn passed(now: Timestamp, from: Timestamp) -> Duration { now.duration_since(from).max(SignedDuration::ZERO).unsigned_abs() }

fn most(timeout: Option<Duration>) -> u64 { timeout.map_or(Duration::MAX, |limit| limit.saturating_sub(Duration::from_nanos(1))).as_secs() / HALF }

fn end(timeout: Option<Duration>, lease: &Lease) -> Option<Duration> {
    let nominal = Duration::from_secs(most(timeout) * HALF).saturating_add(LEASE);
    timeout.is_some().then_some(nominal.max(lease.ends))
}
