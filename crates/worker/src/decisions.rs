//! Decisions: retry and backoff, lease schedule, dead-lettering, cron arithmetic, shutdown order; no I/O, no clock, no async runtime.

use core::iter;
use core::num::NonZero;

use croner::Direction;
use croner::errors::CronError;
use croner::parser::{CronParser, Seconds};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

/// What a worker states as `retry`, each field at the value a worker that states none takes.
#[derive(Debug)]
pub struct Retry {
    /// Deliveries a piece of work takes before it goes to its dead place, every delivery counted.
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    /// The longest delay of a retry the handler states no delay for.
    pub cap: SignedDuration = SignedDuration::from_mins(5),
    /// The place work goes after its attempts.
    pub dead: Dead = Dead::Keep,
}

/// The place work goes after its attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dead {
    /// Kept in the store, where it stays readable.
    Keep,
}

/// How a handler ended one piece of work.
#[derive(Debug, Clone, Copy)]
pub enum Outcome {
    /// The handler completed its work.
    Completed,
    /// The handler asked for a retry after the delay it states, or threw and stated none.
    Retry(Option<SignedDuration>),
    /// The handler failed its work without retry.
    Failed,
}

/// What follows an outcome for the work it ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// The work leaves the store.
    Removed,
    /// The work becomes visible again after this delay.
    Delayed(SignedDuration),
    /// The work goes to this dead place.
    Dead(Dead),
}

/// A lease's length, which each renewal extends it by from the instant of that renewal.
pub const LEASE: SignedDuration = SignedDuration::from_secs(30);

/// A cron expression of five fields and no seconds field, read in UTC.
#[derive(Debug)]
pub struct Cron(croner::Cron);

/// A refusal of the worker, naming its subject.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("unreadable cron expression `{expression}`")]
    Cron { expression: String, source: CronError },
}

/// The delay before the retry of a failure at `attempt`: one second for a first, doubling with each attempt, never above `cap`.
#[must_use]
pub fn delay(attempt: NonZero<u32>, cap: SignedDuration) -> SignedDuration { 2_i64.checked_pow(attempt.get() - 1).map_or(cap, |seconds| SignedDuration::from_secs(seconds).min(cap)) }

/// What follows `outcome` at `attempt`, the store's read count of the work.
#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Retry(stated) if attempt < retry.attempts => Next::Delayed(stated.unwrap_or_else(|| delay(attempt, retry.cap))),
        Outcome::Retry(_) | Outcome::Failed => Next::Dead(retry.dead),
    }
}

/// Offsets from a handler's start at which its lease is renewed, every half lease, each before its `timeout` where one is stated.
pub fn renewals(timeout: Option<SignedDuration>) -> impl Iterator<Item = SignedDuration> {
    let half = LEASE / 2;
    iter::successors(Some(half), move |offset| offset.checked_add(half)).take_while(move |offset| timeout.is_none_or(|timeout| *offset < timeout))
}

/// The slot of `cron` at or before `at` going backward, an instant on a slot being that slot, or the first slot after `at` going forward.
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Result<Timestamp, CronError> {
    let at = at.to_zoned_datetime(TimeZone::UTC);
    match direction {
        Direction::Backward => cron.0.find_previous_occurrence(&at, true),
        Direction::Forward => cron.0.find_next_occurrence(&at, false),
    }
    .map(|slot| slot.timestamp())
}

impl TryFrom<String> for Cron {
    type Error = WorkerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        CronParser::builder().seconds(Seconds::Disallowed).build().parse(&value).map(Self).map_err(|source| WorkerError::Cron { expression: value, source })
    }
}
