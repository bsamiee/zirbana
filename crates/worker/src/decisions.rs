//! Decisions: what follows each outcome, the retry delay, the renewals of a lease, the slots of a cron expression,
//! and the order of shutdown; no I/O, no clock, no async runtime.
//!
//! A message a decision reads or returns is one JSON value tagged as a value with forms is:
//! a bare word for a form with no field, else one key holding its fields.

use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;

use croner::{CronError, Direction, YEAR_UPPER_LIMIT};
use jiff::civil::DateTime;
use jiff::tz::Offset;
use jiff::{Span, SpanRelativeTo, Timestamp};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_with::{MapPreventDuplicates, serde_as};

/// What a worker states as `retry`, each field at the value a worker that states none takes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Retry {
    /// Deliveries a piece of work takes before it goes to its dead place, every delivery counted.
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    /// The longest delay of a retry the handler states no delay for.
    pub cap: Duration = Duration::from_mins(5),
}

/// How a handler ended one piece of work, as its binding sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    /// The handler completed its work.
    Completed,
    /// The handler asked for a retry.
    Retry {
        /// The delay it states, or none where it threw.
        #[serde(default, deserialize_with = "duration")]
        delay: Option<Duration>,
    },
    /// The handler failed its work without retry.
    Failed,
}

/// A payload a binding sends into a queue.
#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// The work, as JSON the core never reads.
    pub payload: Box<RawValue>,
    /// The dedup key: a send of a key some waiting or running message holds returns that message.
    pub key: Option<String>,
    /// How long the message stays hidden after its send.
    #[serde(default, deserialize_with = "duration")]
    pub delay: Option<Duration>,
    /// Text by name its language's layer fills, `traceparent` of its current span among them, that reaches the work's envelope.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// One piece of work a poll hands out: the store's own row and its payload.
#[derive(Debug, Serialize)]
pub struct Envelope {
    /// The id the store issued, as text.
    pub id: String,
    /// The store's read count of the work, this delivery included.
    pub attempt: NonZero<u32>,
    /// The instant the work was sent.
    pub enqueued: Timestamp,
    /// Text by name the work carries beside its payload.
    pub headers: BTreeMap<String, String>,
    /// The work, as JSON the core never reads.
    pub payload: Box<RawValue>,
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

/// What a poll returns to a binding.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Poll {
    /// One piece of work for a handler.
    Work(Envelope),
    /// The running work of one id, the text its envelope holds, is cancelled for its reason.
    Cancel { id: String, reason: Reason },
    /// The worker hands out nothing more, the last result a poll returns.
    Shutdown,
}

/// Why running work is cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// Its handler's `timeout` passed.
    Timeout,
    /// Its worker shut down past the grace period.
    Shutdown,
}

/// A lease's length, which each renewal extends it by from the instant of that renewal.
pub(crate) const LEASE: Duration = Duration::from_secs(30);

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

/// What follows `outcome` at `attempt`, the store's read count of the work.
///
/// A retry the handler states no delay for waits one second at a first attempt, doubling with each attempt, never above `cap`.
#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    let backoff = 2_u64.checked_pow(attempt.get() - 1).map_or(retry.cap, |seconds| Duration::from_secs(seconds).min(retry.cap));
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Retry { delay } if attempt < retry.attempts => Next::Delayed(delay.unwrap_or(backoff)),
        Outcome::Retry { delay: _ } | Outcome::Failed => Next::Dead,
    }
}

/// Offsets from a handler's start at which its lease is renewed, every half lease, each before its `timeout` where one is stated.
///
/// Half of the 30-second lease is whole seconds, so the renewals are counted and never stepped: each multiple of it up to the whole seconds
/// a nanosecond before `timeout`, the last read from the end at once.
pub fn renewals(timeout: Option<Duration>) -> impl DoubleEndedIterator<Item = Duration> {
    let half = const { LEASE.as_secs() / 2 };
    let before = timeout.map_or(Duration::MAX, |timeout| timeout.saturating_sub(Duration::from_nanos(1)));
    (1..=before.as_secs() / half).map(move |renewal| Duration::from_secs(renewal * half))
}

/// What polls return in order, `elapsed` into a shutdown of `grace`, while the work of `running` runs.
///
/// Nothing is returned while work runs inside the grace, then a cancel of each by shutdown, and a shutdown last, at once where nothing runs.
pub fn shutdown(grace: Duration, elapsed: Duration, running: impl IntoIterator<Item = String>) -> impl Iterator<Item = Poll> {
    let mut running = running.into_iter().peekable();
    let ended = elapsed >= grace || running.peek().is_none();
    ended.then(|| running.map(|id| Poll::Cancel { id, reason: Reason::Shutdown }).chain(iter::once(Poll::Shutdown))).into_iter().flatten()
}

/// The slot of `cron` at or before `at` going backward, an instant on a slot being that slot, or the first slot after `at` going forward.
///
/// Five fields name no year, and the Gregorian calendar repeats every 400 years: the search runs on `at` in UTC moved into the years 2000 to 2399,
/// inside the years croner searches, and its slot moves back as many years, refused where it lies past the instants a timestamp holds.
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Result<Timestamp, WorkerError> {
    let datetime = Offset::UTC.to_datetime(at);
    let shift = (datetime.year() - 2000).div_euclid(400) * 400;
    let range = |source| WorkerError::SlotRange { expression: String::from(&*cron.expression), at, source };
    let moved = datetime.with().year(datetime.year() - shift).build().map_err(range)?;
    let found = match direction {
        Direction::Backward => cron.schedule.find_previous_occurrence(&moved, true),
        Direction::Forward => cron.schedule.find_next_occurrence(&moved, false),
    }
    .map_err(|source| WorkerError::Slot { expression: String::from(&*cron.expression), at, source })?;
    found.with().year(found.year() + shift).build().and_then(|slot| Offset::UTC.to_timestamp(slot)).map_err(range)
}

impl FromStr for Cron {
    type Err = WorkerError;

    /// Reads `s`, refused unless it holds five fields and names a slot.
    ///
    /// A leap day falls on each weekday within 40 years, across a century with no leap day too, so the 40 years before croner's last year
    /// hold every calendar a year takes, and an expression naming no slot in them names none.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let count = s.split_whitespace().count();
        (count == 5).ok_or_else(|| WorkerError::Fields { expression: s.to_owned(), count })?;
        s.parse::<croner::Cron>()
            .and_then(|schedule| {
                schedule
                    .find_next_occurrence(&const { DateTime::constant(i16::try_from(YEAR_UPPER_LIMIT - 40).ok().unwrap(), 1, 1, 0, 0, 0, 0) }, true)
                    .map(|_| Self { expression: Box::from(s), schedule })
            })
            .map_err(|source| WorkerError::Cron { expression: s.to_owned(), source })
    }
}

/// Reads a time of a message as a document's: text jiff reads, above zero, with a day of 24 hours, as every day of UTC is.
fn duration<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
where D: Deserializer<'de> {
    Option::<Span>::deserialize(deserializer)?
        .map(|span| match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if length.is_positive() => Ok(length.unsigned_abs()),
            Ok(_) => Err(D::Error::custom(format_args!("`{span:#}` is not above zero"))),
            Err(source) => Err(D::Error::custom(format_args!("`{span:#}` has no fixed length: {source}"))),
        })
        .transpose()
}
