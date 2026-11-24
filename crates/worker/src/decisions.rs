//! Decisions: what follows each outcome, the retry delay, the renewals of a lease, and the slots of a cron expression; no I/O, no clock, no async runtime.

use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;

use croner::parser::{CronParser, Seconds};
use croner::{CronError, Direction};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;

/// What a worker states as `retry`, each field at the value a worker that states none takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Retry {
    /// Deliveries a piece of work takes before it goes to its dead place, every delivery counted.
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    /// The longest delay of a retry the handler states no delay for.
    pub cap: Duration = Duration::from_mins(5),
}

/// How a handler ended one piece of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The handler completed its work.
    Completed,
    /// The handler asked for a retry after the delay it states, or threw and stated none.
    Retry(Option<Duration>),
    /// The handler failed its work without retry.
    Failed,
}

/// What follows an outcome for the work it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// The work leaves the store.
    Removed,
    /// The work becomes visible again after this delay.
    Delayed(Duration),
    /// The work goes to its dead place.
    Dead,
}

/// A lease's length, which each renewal extends it by from the instant of that renewal.
pub const LEASE: Duration = Duration::from_secs(30);

/// A cron expression of five fields and no seconds field, read in UTC, that names at least one slot.
#[derive(Debug, Clone)]
pub struct Cron {
    expression: Box<str>,
    schedule: croner::Cron,
}

/// A refusal of the worker, naming its subject.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("cron expression `{expression}` holds {count} fields, where a cron expression holds five")]
    Fields { expression: String, count: usize },
    #[error("refused cron expression `{expression}`")]
    Cron { expression: String, source: CronError },
    #[error("no slot of cron expression `{expression}` from {at}")]
    Slot { expression: String, at: Timestamp, source: CronError },
    #[error("the slot of cron expression `{expression}` from {at} lies past the instants a timestamp holds")]
    SlotRange { expression: String, at: Timestamp, source: jiff::Error },
}

/// What follows `outcome` at `attempt`, the store's read count of the work. A retry the handler states no delay for waits one second at a first attempt, doubling with each attempt, never above `cap`.
#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Retry(stated) if attempt < retry.attempts =>
            Next::Delayed(stated.unwrap_or_else(|| 2_u64.checked_pow(attempt.get() - 1).map_or(retry.cap, |seconds| Duration::from_secs(seconds).min(retry.cap)))),
        Outcome::Retry(_) | Outcome::Failed => Next::Dead,
    }
}

/// Offsets from a handler's start at which its lease is renewed, every half lease, each before its `timeout` where one is stated.
pub fn renewals(timeout: Option<Duration>) -> impl Iterator<Item = Duration> {
    let half = LEASE / 2;
    iter::successors(Some(half), move |offset| offset.checked_add(half)).take_while(move |offset| timeout.is_none_or(|timeout| *offset < timeout))
}

/// The slot of `cron` at or before `at` going backward, an instant on a slot being that slot, or the first slot after `at` going forward.
///
/// Five fields name no year, and the Gregorian calendar repeats every 400 years: the search runs on `at` in UTC moved into the years 2000 to 2399,
/// inside the years croner searches, and its slot moves back as many years, refused where it lies past the instants a timestamp holds.
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Result<Timestamp, WorkerError> {
    let datetime = Offset::UTC.to_datetime(at);
    let shift = (datetime.year() - 2000).div_euclid(400) * 400;
    let range = |source| WorkerError::SlotRange { expression: cron.expression.to_string(), at, source };
    let moved = datetime.with().year(datetime.year() - shift).build().map_err(range)?;
    let found = match direction {
        Direction::Backward => cron.schedule.find_previous_occurrence(&moved, true),
        Direction::Forward => cron.schedule.find_next_occurrence(&moved, false),
    }
    .map_err(|source| WorkerError::Slot { expression: cron.expression.to_string(), at, source })?;
    found.with().year(found.year() + shift).build().and_then(|slot| Offset::UTC.to_timestamp(slot)).map_err(range)
}

impl FromStr for Cron {
    type Err = WorkerError;

    /// Reads `s`, refused unless it holds five fields and names a slot.
    ///
    /// The 28 years before croner's last year, 5000, hold every calendar a year takes, so an expression naming no slot in them names none.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let count = s.split_whitespace().count();
        (count == 5).ok_or_else(|| WorkerError::Fields { expression: s.to_owned(), count })?;
        CronParser::builder()
            .seconds(Seconds::Disallowed)
            .build()
            .parse(s)
            .and_then(|schedule| schedule.find_next_occurrence(&DateTime::constant(4972, 1, 1, 0, 0, 0, 0), true).map(|_| Self { expression: Box::from(s), schedule }))
            .map_err(|source| WorkerError::Cron { expression: s.to_owned(), source })
    }
}
