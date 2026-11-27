use core::iter;
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::sync::Arc;

use croner::{CronError, Direction};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, SpanRelativeTo, Timestamp};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub source: Source,
    #[serde_as(deserialize_as = "Option<Time>")]
    pub timeout: Option<Duration>,
    #[serde(default)]
    pub retry: Retry,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "store", rename_all = "lowercase")]
pub enum Source {
    Memory,
    Postgres { url: String, name: String },
}

#[serde_as]
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    pub attempts: NonZero<u32>,
    #[serde_as(deserialize_as = "Time")]
    pub cap: Duration,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Decision 504: field defaults are a nightly feature"))]
impl Default for Retry {
    fn default() -> Self { Self { attempts: const { NonZero::new(5).unwrap() }, cap: Duration::from_mins(5) } }
}

#[serde_as]
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shutdown {
    #[serde_as(deserialize_as = "Time")]
    pub grace: Duration,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Decision 504: field defaults are a nightly feature"))]
impl Default for Shutdown {
    fn default() -> Self { Self { grace: Duration::from_secs(8) } }
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    Completed,
    Retry {
        #[serde_as(deserialize_as = "Option<Time>")]
        delay: Option<Duration>,
    },
    Failed,
    Diverged,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub payload: Box<RawValue>,
    pub key: Option<String>,
    #[serde_as(deserialize_as = "Option<Time>")]
    pub delay: Option<Duration>,
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct Envelope {
    pub id: String,
    pub delivery: String,
    pub attempt: NonZero<u32>,
    pub enqueued: Timestamp,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Removed,
    Delayed(Duration),
    Dead(Cause),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Cause {
    Failed,
    Attempts,
    Diverged,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Poll {
    Work(Envelope),
    Cancel { id: String, reason: Reason },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Timeout,
    Shutdown,
}

pub(crate) const LEASE: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) struct Leases {
    timeout: Option<Duration>,
    held: BTreeMap<String, Lease>,
    stopping: Option<Stopping>,
}

#[derive(Debug)]
pub(crate) struct Lease {
    pub(crate) delivery: String,
    pub(crate) attempt: NonZero<u32>,
    since: Timestamp,
    renewed: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
enum Stopping {
    Grace { began: Timestamp, grace: Duration },
    Ended,
}

#[derive(Debug)]
pub(crate) enum Step {
    Answer(Option<Poll>),
    Release(String, #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "The memory store is its own server and releases by id alone"))] Lease),
    Lease,
}

impl Leases {
    pub(crate) const fn new(timeout: Option<Duration>) -> Self { Self { timeout, held: BTreeMap::new(), stopping: None } }

    pub(crate) fn hand(&mut self, id: String, delivery: String, attempt: NonZero<u32>, now: Timestamp) { self.held.insert(id, Lease { delivery, attempt, since: now, renewed: Some(0) }); }

    pub(crate) fn timed_out(&mut self, now: Timestamp) -> Option<Poll> {
        let timeout = self.timeout?;
        let (id, lease) = self.held.iter_mut().find(|(_, lease)| lease.renewed.is_some() && lease.since.checked_add(timeout).is_ok_and(|due| due <= now))?;
        lease.renewed = None;
        Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout })
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn renewing(&self, now: Timestamp) -> Vec<(String, String, usize)> {
        let timeout = self.timeout;
        self.held
            .iter()
            .filter_map(|(id, lease)| {
                let due = renewals(timeout).take_while(|offset| lease.since.checked_add(*offset).is_ok_and(|at| at <= now)).count();
                lease.renewed.filter(|made| *made < due)?;
                Some((id.clone(), lease.delivery.clone(), due))
            })
            .collect()
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn renewed(&mut self, id: &str, made: usize) {
        if let Some(lease) = self.held.get_mut(id) {
            lease.renewed = lease.renewed.and(Some(made));
        }
    }

    pub(crate) fn lapsed(&mut self, now: Timestamp) -> impl Iterator<Item = String> {
        let timeout = self.timeout;
        self.held.extract_if(.., move |_, lease| lease.renewed.is_none() && lapsed(timeout, lease, now)).map(|(id, _)| id)
    }

    pub(crate) fn due(&self, now: Timestamp) -> Option<Duration> {
        let timeout = self.timeout;
        let leases = self.held.values().flat_map(|lease| match lease.renewed {
            Some(made) => [timeout, renewals(timeout).nth(made)].map(|offset| offset.and_then(|offset| left(now, lease.since, offset))),
            None => [ending(timeout).and_then(|offset| left(now, lease.since, offset)), None],
        });
        let grace = match self.stopping {
            Some(Stopping::Grace { began, grace }) => left(now, began, grace),
            Some(Stopping::Ended) | None => None,
        };
        iter::chain(leases.flatten(), grace).min()
    }

    pub(crate) fn holds(&self, id: &str) -> bool { self.held.contains_key(id) }

    pub(crate) fn lapsed_by(&self, lease: &Lease, now: Timestamp) -> bool { lapsed(self.timeout, lease, now) }

    pub(crate) fn take(&mut self, id: &str, delivery: &str) -> Option<Lease> {
        match self.held.entry(id.to_owned()) {
            Entry::Occupied(held) if held.get().delivery == delivery => Some(held.remove()),
            Entry::Occupied(_) | Entry::Vacant(_) => None,
        }
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn forget(&mut self, id: &str) { self.held.remove(id); }

    pub(crate) fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.stopping.get_or_insert(Stopping::Grace { began: now, grace: asked.grace }); }

    pub(crate) fn stop(&mut self, now: Timestamp) -> Step {
        let Some(Stopping::Grace { began, grace }) = self.stopping else {
            return self.stopping.map_or(Step::Lease, |_| Step::Answer(None));
        };
        let elapsed = now.duration_since(began).max(SignedDuration::ZERO).unsigned_abs();
        let running = self.held.iter().find(|(_, lease)| lease.renewed.is_some()).map(|(id, _)| id.clone());
        match shutdown(grace, elapsed, running).next() {
            Some(Poll::Cancel { id, reason: _ }) => self.held.remove_entry(&id).map_or(Step::Answer(None), |(id, lease)| Step::Release(id, lease)),
            Some(Poll::Shutdown) => {
                self.stopping = Some(Stopping::Ended);
                Step::Answer(Some(Poll::Shutdown))
            }
            Some(Poll::Work(_)) | None => Step::Answer(None),
        }
    }
}

fn ending(timeout: Option<Duration>) -> Option<Duration> { Some(renewals(Some(timeout?)).next_back().unwrap_or_default().saturating_add(LEASE)) }

fn lapsed(timeout: Option<Duration>, lease: &Lease, now: Timestamp) -> bool { ending(timeout).is_some_and(|offset| lease.since.checked_add(offset).is_ok_and(|end| end <= now)) }

pub(crate) fn left(now: Timestamp, from: Timestamp, offset: Duration) -> Option<Duration> {
    let elapsed = now.duration_since(from).max(SignedDuration::ZERO).unsigned_abs();
    offset.checked_sub(elapsed).filter(|left| !left.is_zero())
}

#[derive(Debug, Clone)]
pub struct Cron(croner::Cron);

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("cron expression `{expression}` holds {count} fields, where a cron expression holds five")]
    Fields { expression: String, count: usize },
    #[error("refused cron expression `{expression}`")]
    Cron { expression: String, source: CronError },
    #[error("the runtime the core builds for a process with none did not start")]
    Runtime { source: Arc<io::Error> },
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    Postgres(#[from] crate::postgres::PostgresError),
    #[cfg(not(feature = "postgres"))]
    #[error("a worker opened on the PostgreSQL store, which this build of the core leaves out")]
    Unbuilt,
    #[cfg(feature = "postgres")]
    #[error("a worker on the PostgreSQL store takes no send, which the `Sender` of its database makes")]
    Shared,
    #[error("the worker shut down, and the memory queue it held with it")]
    Ended,
}

#[must_use]
pub fn next(retry: &Retry, attempt: NonZero<u32>, outcome: Outcome) -> Next {
    let backoff = || 2_u64.checked_pow(attempt.get() - 1).map_or(retry.cap, |seconds| Duration::from_secs(seconds).min(retry.cap));
    match outcome {
        Outcome::Completed => Next::Removed,
        Outcome::Failed => Next::Dead(Cause::Failed),
        Outcome::Diverged => Next::Dead(Cause::Diverged),
        Outcome::Retry { delay: _ } if attempt >= retry.attempts => Next::Dead(Cause::Attempts),
        Outcome::Retry { delay } => Next::Delayed(delay.unwrap_or_else(backoff)),
    }
}

#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, reason = "Every store and binding reads it, outside the crate"))]
pub fn renewals(timeout: Option<Duration>) -> impl DoubleEndedIterator<Item = Duration> {
    let half = const { LEASE.as_secs() / 2 };
    let before = timeout.map_or(Duration::MAX, |timeout| timeout.saturating_sub(Duration::from_nanos(1)));
    (1..=before.as_secs() / half).map(move |renewal| Duration::from_secs(renewal * half))
}

#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, reason = "Every store and binding reads it, outside the crate"))]
pub fn shutdown(grace: Duration, elapsed: Duration, running: impl IntoIterator<Item = String>) -> impl Iterator<Item = Poll> {
    let mut running = running.into_iter().peekable();
    let ended = elapsed >= grace || running.peek().is_none();
    ended.then(|| running.map(|id| Poll::Cancel { id, reason: Reason::Shutdown }).chain(iter::once(Poll::Shutdown))).into_iter().flatten()
}

#[must_use]
pub fn slot(cron: &Cron, at: Timestamp, direction: Direction) -> Option<Timestamp> {
    let shift = const { SignedDuration::from_hours(146_097 * 24) } * i32::from((at.to_zoned_datetime(TimeZone::UTC).year() - 2000).div_euclid(400));
    let moved = (at - shift).to_zoned_datetime(TimeZone::UTC);
    let mut found = match direction {
        Direction::Backward => cron.0.iter_from(moved, Direction::Backward),
        Direction::Forward => cron.0.iter_after(moved),
    };
    let slot = found.next()?.timestamp().as_duration() + shift;
    (Timestamp::MIN.as_duration()..=Timestamp::MAX.as_duration()).contains(&slot).then(|| Timestamp::UNIX_EPOCH + slot)
}

impl FromStr for Cron {
    type Err = WorkerError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let count = s.split_whitespace().count();
        (count == 5).ok_or_else(|| WorkerError::Fields { expression: s.to_owned(), count })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = s.parse::<croner::Cron>().map_err(refused)?;
        schedule.find_next_occurrence(&const { DateTime::constant(2000, 1, 1, 0, 0, 0, 0) }, true).map(|_| Self(schedule)).map_err(refused)
    }
}

struct Time;

impl<'de> DeserializeAs<'de, Duration> for Time {
    fn deserialize_as<D>(deserializer: D) -> Result<Duration, D::Error>
    where D: Deserializer<'de> {
        let span = Span::deserialize(deserializer)?;
        match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if length.is_positive() => Ok(length.unsigned_abs()),
            Ok(_) => Err(D::Error::custom(format_args!("`{span:#}` is not above zero"))),
            Err(source) => Err(D::Error::custom(format_args!("`{span:#}` has no fixed length: {source}"))),
        }
    }
}
