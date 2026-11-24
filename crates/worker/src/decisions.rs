//! Decisions: what follows each outcome, the retry delay, the renewals of a lease, and the slots of a cron expression; no I/O, no clock, no async runtime.

use core::iter;
use core::num::NonZero;
use core::str::FromStr;

use croner::errors::CronError;
use croner::parser::{CronParser, Seconds};
use croner::{Direction, YEAR_LOWER_LIMIT, YEAR_UPPER_LIMIT};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

/// What a worker states as `retry`, each field at the value a worker that states none takes.
#[derive(Debug)]
pub struct Retry {
    /// Deliveries a piece of work takes before it goes to its dead place, every delivery counted.
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    /// The longest delay of a retry the handler states no delay for.
    pub cap: SignedDuration = SignedDuration::from_mins(5),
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
    /// The work goes to its dead place.
    Dead,
}

/// A lease's length, which each renewal extends it by from the instant of that renewal.
pub const LEASE: SignedDuration = SignedDuration::from_secs(30);

/// A cron expression of five fields and no seconds field, read in UTC, that names at least one slot.
#[derive(Debug)]
pub struct Cron(croner::Cron);

/// A refusal of the worker, naming its subject.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("refused cron expression `{expression}`")]
    Cron { expression: String, source: CronError },
    #[error("no slot of cron expression `{expression}` from {at}")]
    Slot { expression: String, at: Timestamp, source: CronError },
}

/// What follows `outcome` at `attempt`, the store's read count of the work. A retry the handler states no delay for waits one second at a first attempt, doubling with each attempt, never above `cap`.
#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Retry(stated) if attempt < retry.attempts =>
            Next::Delayed(stated.unwrap_or_else(|| 2_i64.checked_pow(attempt.get() - 1).map_or(retry.cap, |seconds| SignedDuration::from_secs(seconds).min(retry.cap)))),
        Outcome::Retry(_) | Outcome::Failed => Next::Dead,
    }
}

/// Offsets from a handler's start at which its lease is renewed, every half lease, each before its `timeout` where one is stated.
pub fn renewals(timeout: Option<SignedDuration>) -> impl Iterator<Item = SignedDuration> {
    let half = LEASE / 2;
    iter::successors(Some(half), move |offset| offset.checked_add(half)).take_while(move |offset| timeout.is_none_or(|timeout| *offset < timeout))
}

/// The slot of `cron` at or before `at` going backward, an instant on a slot being that slot, or the first slot after `at` going forward, refused for an instant outside the years croner searches.
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Result<Timestamp, WorkerError> {
    let zoned = at.to_zoned_datetime(TimeZone::UTC);
    (YEAR_LOWER_LIMIT..=YEAR_UPPER_LIMIT)
        .contains(&i32::from(zoned.year()))
        .ok_or(CronError::TimeSearchLimitExceeded)
        .and_then(|()| match direction {
            Direction::Backward => cron.0.find_previous_occurrence(&zoned, true),
            Direction::Forward => cron.0.find_next_occurrence(&zoned, false),
        })
        .map(|slot| slot.timestamp())
        .map_err(|source| WorkerError::Slot { expression: cron.0.as_str().to_owned(), at, source })
}

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        CronParser::builder()
            .seconds(Seconds::Disallowed)
            .build()
            .parse(s)
            .and_then(|cron| cron.find_next_occurrence(&Timestamp::UNIX_EPOCH.to_zoned_datetime(TimeZone::UTC), true).map(|_| Self(cron)))
            .map_err(|source| WorkerError::Cron { expression: s.to_owned(), source })
    }
}
