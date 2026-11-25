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

/// The message a binding opens a worker with.
#[serde_as]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    /// Where its work comes from.
    pub source: Source,
    /// How long one piece of work can take, with no end where it states none.
    #[serde_as(deserialize_as = "Option<Time>")]
    pub timeout: Option<Duration>,
    /// Its retries.
    #[serde(default)]
    pub retry: Retry,
}

/// Where a worker's work comes from, tagged by the word of its store.
///
/// A form with no field reads past any other key beside its tag, as serde reads every internally tagged form, which decision 442 accepts of
/// a message only a binding this product generates writes.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "store", rename_all = "lowercase")]
pub enum Source {
    /// A queue held in memory, as `memory()` returns it.
    Memory,
    /// A queue of the work schema in the PostgreSQL database `url` names, as a record's link `{ store, url, name }` holds it (decision 564).
    Postgres { url: String, name: String },
}

/// What a worker states as `retry`, each field it leaves out taking its default, the value a worker that states none takes.
#[serde_as]
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    /// Deliveries a piece of work takes before it goes to its dead place, every delivery counted.
    pub attempts: NonZero<u32>,
    /// The longest delay of a retry the handler states no delay for.
    #[serde_as(deserialize_as = "Time")]
    pub cap: Duration,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Decision 504: field defaults are a nightly feature"))]
impl Default for Retry {
    /// Five attempts under a cap of five minutes.
    fn default() -> Self { Self { attempts: const { NonZero::new(5).unwrap() }, cap: Duration::from_mins(5) } }
}

/// The message a binding asks a worker's shutdown with.
#[serde_as]
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shutdown {
    /// How long running work has to finish before it is cancelled.
    #[serde_as(deserialize_as = "Time")]
    pub grace: Duration,
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(manual_default_field_values, reason = "Decision 504: field defaults are a nightly feature"))]
impl Default for Shutdown {
    /// A grace of 8 seconds, inside the 10 seconds Docker waits between `TERM` and `KILL` (decision 321).
    fn default() -> Self { Self { grace: Duration::from_secs(8) } }
}

/// How a handler ended one piece of work, as its binding sends it.
#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Outcome {
    /// The handler completed its work.
    Completed,
    /// The handler asked for a retry.
    Retry {
        /// The delay it states, or none where it threw.
        #[serde_as(deserialize_as = "Option<Time>")]
        delay: Option<Duration>,
    },
    /// The handler failed its work without retry.
    Failed,
    /// The handler's replay met a step other than its next recorded one, which the work schema refuses as `ZW004` (decision 565).
    Diverged,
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
    #[serde_as(deserialize_as = "Option<Time>")]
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
    /// The text the store issued for the lease this delivery holds, which its completion names.
    pub delivery: String,
    /// The store's read count of the work, this delivery included.
    pub attempt: NonZero<u32>,
    /// The instant the work was sent.
    pub enqueued: Timestamp,
    /// Text by name the work carries beside its payload, and in its dead place `dead` naming the cause.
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
    /// The work goes to its dead place, its header `dead` naming the cause.
    Dead(Cause),
}

/// Why work went to its dead place, the word its header `dead` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Cause {
    /// Its handler failed it without retry.
    Failed,
    /// It used every attempt its worker states.
    Attempts,
    /// Its replay met a step other than its next recorded one.
    Diverged,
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

/// The leases a core handed to its binding's handlers and the shutdown that ends them, which both stores decide alike on the clock their
/// caller passes.
#[derive(Debug)]
pub(crate) struct Leases {
    timeout: Option<Duration>,
    held: BTreeMap<String, Lease>,
    stopping: Option<Stopping>,
}

/// One lease a handler holds, under the delivery token its completion names.
#[derive(Debug)]
pub(crate) struct Lease {
    pub(crate) delivery: String,
    pub(crate) attempt: NonZero<u32>,
    since: Timestamp,
    /// Renewals made since `since`, none once its `timeout` cancelled it.
    renewed: Option<usize>,
}

/// Where a shutdown stands once it starts.
#[derive(Debug, Clone, Copy)]
enum Stopping {
    /// Running work has `grace` from `began` to finish.
    Grace { began: Timestamp, grace: Duration },
    /// A poll returned the shutdown, and no poll returns anything again.
    Ended,
}

/// What a poll does once no `timeout` cancels.
#[derive(Debug)]
pub(crate) enum Step {
    /// It returns this and changes nothing in its store.
    Answer(Option<Poll>),
    /// It releases this lease in its store and returns its cancel by shutdown.
    Release(String, #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "The memory store is its own server and releases by id alone"))] Lease),
    /// It leases visible work.
    Lease,
}

impl Leases {
    pub(crate) const fn new(timeout: Option<Duration>) -> Self { Self { timeout, held: BTreeMap::new(), stopping: None } }

    /// Holds the lease of `id` under `delivery`, handed out at `now`.
    pub(crate) fn hand(&mut self, id: String, delivery: String, attempt: NonZero<u32>, now: Timestamp) { self.held.insert(id, Lease { delivery, attempt, since: now, renewed: Some(0) }); }

    /// The cancel of a lease whose `timeout` passed by `now`, at most once each, the lease held on until it lapses (decision 128).
    pub(crate) fn timed_out(&mut self, now: Timestamp) -> Option<Poll> {
        let timeout = self.timeout?;
        let (id, lease) = self.held.iter_mut().find(|(_, lease)| lease.renewed.is_some() && lease.since.checked_add(timeout).is_ok_and(|due| due <= now))?;
        lease.renewed = None;
        Some(Poll::Cancel { id: id.clone(), reason: Reason::Timeout })
    }

    /// The id and delivery of each lease whose next renewal fell due by `now`, beside the renewals due by then, none of a lease its `timeout`
    /// cancelled; a renewal counts once `renewed` records it, so one its store failed falls due again at once.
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

    /// Records `made` renewals of the lease of `id`, which its store renewed, unless its `timeout` cancelled it meanwhile.
    #[cfg(feature = "postgres")]
    pub(crate) fn renewed(&mut self, id: &str, made: usize) {
        if let Some(lease) = self.held.get_mut(id) {
            lease.renewed = lease.renewed.and(Some(made));
        }
    }

    /// Removes each lease its `timeout` cancelled whose last lease ended by `now`, yielding its id.
    pub(crate) fn lapsed(&mut self, now: Timestamp) -> impl Iterator<Item = String> {
        let timeout = self.timeout;
        self.held.extract_if(.., move |_, lease| lease.renewed.is_none() && lapsed(timeout, lease, now)).map(|(id, _)| id)
    }

    /// How long from `now` until a poll answers otherwise than it does at `now` with no lease taken: a `timeout`, a renewal, the end of a
    /// cancelled lease, or the end of a shutdown's grace, none where no lease runs and no shutdown waits.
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

    /// Whether `id` is held by a lease.
    pub(crate) fn holds(&self, id: &str) -> bool { self.held.contains_key(id) }

    /// Whether `lease` ended by `now`, one lease past its last renewal before its `timeout`, and never where it states none, as its renewals
    /// never stop (decision 309).
    pub(crate) fn lapsed_by(&self, lease: &Lease, now: Timestamp) -> bool { lapsed(self.timeout, lease, now) }

    /// The lease of `id`, ended, where `delivery` holds it (decision 563).
    pub(crate) fn take(&mut self, id: &str, delivery: &str) -> Option<Lease> {
        match self.held.entry(id.to_owned()) {
            Entry::Occupied(held) if held.get().delivery == delivery => Some(held.remove()),
            Entry::Occupied(_) | Entry::Vacant(_) => None,
        }
    }

    /// Forgets the lease of `id`, which its store found no longer held.
    #[cfg(feature = "postgres")]
    pub(crate) fn forget(&mut self, id: &str) { self.held.remove(id); }

    /// Starts at `now` the shutdown `asked` states, whose running work has its grace to finish, unless one started before.
    pub(crate) fn shutdown(&mut self, asked: Shutdown, now: Timestamp) { self.stopping.get_or_insert(Stopping::Grace { began: now, grace: asked.grace }); }

    /// What follows at `now` once no `timeout` cancels: under shutdown what its order returns, the lease it cancels released, else a lease.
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

/// How long after its read a lease ends under `timeout`, one lease past its last renewal before it, none where no `timeout` is stated.
fn ending(timeout: Option<Duration>) -> Option<Duration> { Some(renewals(Some(timeout?)).next_back().unwrap_or_default().saturating_add(LEASE)) }

/// Whether `lease` ended by `now` under `timeout`, never where none is stated or past the last instant.
fn lapsed(timeout: Option<Duration>, lease: &Lease, now: Timestamp) -> bool { ending(timeout).is_some_and(|offset| lease.since.checked_add(offset).is_ok_and(|end| end <= now)) }

/// How long from `now` until `offset` past `from` falls, none once it fell.
pub(crate) fn left(now: Timestamp, from: Timestamp, offset: Duration) -> Option<Duration> {
    let elapsed = now.duration_since(from).max(SignedDuration::ZERO).unsigned_abs();
    offset.checked_sub(elapsed).filter(|left| !left.is_zero())
}

/// A cron expression of five fields and no seconds field, read in UTC, that names a slot in every 40 years.
#[derive(Debug, Clone)]
pub struct Cron(croner::Cron);

/// A refusal of a cron expression, naming its text, or a failure of a worker's task.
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

/// What follows `outcome` at `attempt`, the store's read count of the work.
///
/// A retry the handler states no delay for waits one second at a first attempt, doubling with each attempt, never above `cap`.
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

/// Offsets from a handler's start at which its lease is renewed, every half lease, each before its `timeout` where one is stated.
///
/// Half of the 30-second lease is whole seconds, so the renewals are counted and never stepped: each multiple of it up to the whole seconds
/// a nanosecond before `timeout`, the last read from the end at once.
#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, reason = "Every store and binding reads it, outside the crate"))]
pub fn renewals(timeout: Option<Duration>) -> impl DoubleEndedIterator<Item = Duration> {
    let half = const { LEASE.as_secs() / 2 };
    let before = timeout.map_or(Duration::MAX, |timeout| timeout.saturating_sub(Duration::from_nanos(1)));
    (1..=before.as_secs() / half).map(move |renewal| Duration::from_secs(renewal * half))
}

/// What polls return in order, `elapsed` into a shutdown of `grace`, while the work of `running` runs.
///
/// Nothing is returned while work runs inside the grace, then a cancel of each by shutdown, and a shutdown last, at once where nothing runs.
#[cfg_attr(all(test, dylint_lib = "rasm_lints"), expect(single_reader, reason = "Every store and binding reads it, outside the crate"))]
pub fn shutdown(grace: Duration, elapsed: Duration, running: impl IntoIterator<Item = String>) -> impl Iterator<Item = Poll> {
    let mut running = running.into_iter().peekable();
    let ended = elapsed >= grace || running.peek().is_none();
    ended.then(|| running.map(|id| Poll::Cancel { id, reason: Reason::Shutdown }).chain(iter::once(Poll::Shutdown))).into_iter().flatten()
}

/// The slot of `cron` at or before `at` going backward, an instant on a slot being that slot, or the first slot after `at` going forward,
/// and none where that slot lies past the instants a timestamp holds.
///
/// Five fields name no year, and the Gregorian calendar repeats every 400 years of 146 097 days: the search runs on `at` moved by whole
/// cycles into the years 2000 to 2399, where croner finds a slot of every expression `Cron` accepts within 40 years and inside its years,
/// since a leap day falls on each weekday within 40 years, across a century with no leap day too, and the slot moves back by as many cycles.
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

    /// Reads `s`, refused unless it holds five fields and names a slot from the year 2000 on, where `slot` searches.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let count = s.split_whitespace().count();
        (count == 5).ok_or_else(|| WorkerError::Fields { expression: s.to_owned(), count })?;
        let refused = |source| WorkerError::Cron { expression: s.to_owned(), source };
        let schedule = s.parse::<croner::Cron>().map_err(refused)?;
        schedule.find_next_occurrence(&const { DateTime::constant(2000, 1, 1, 0, 0, 0, 0) }, true).map(|_| Self(schedule)).map_err(refused)
    }
}

/// A time of a message, read as a document's: text jiff reads, above zero, with a day of 24 hours, as every day of UTC is.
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
