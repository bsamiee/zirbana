use core::{iter, time::Duration};
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;
use crate::alerts::AlertState;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Duration")]
pub(crate) struct Interval(Duration);

impl TryFrom<Duration> for Interval {
    type Error = InvalidSetting;

    fn try_from(length: Duration) -> Result<Self, Self::Error> { (!length.is_zero()).then_some(Self(length)).ok_or_else(|| InvalidSetting::new("interval", "is zero")) }
}

impl Interval {
    fn start_from(self, anchor: Timestamp, time: Timestamp) -> Timestamp { Timestamp::from_nanosecond(time.as_nanosecond() - self.remainder(anchor, time)).unwrap_or(Timestamp::MIN) }

    fn next_from(self, anchor: Timestamp, time: Timestamp) -> Timestamp { Timestamp::from_nanosecond(time.as_nanosecond() + self.remainder(time, anchor)).unwrap_or(Timestamp::MAX) }

    fn preceding(self, start: Timestamp) -> Option<Timestamp> { start.checked_sub(self.0).ok() }

    fn following(self, start: Timestamp) -> Timestamp { start.checked_add(self.0).unwrap_or(Timestamp::MAX) }

    fn remainder(self, from: Timestamp, to: Timestamp) -> i128 { to.duration_since(from).as_nanos().rem_euclid(self.0.as_nanos().cast_signed()) }
}

#[cfg(feature = "probes")]
impl Interval {
    pub(crate) fn start(self, time: Timestamp) -> Timestamp { self.start_from(Timestamp::UNIX_EPOCH, time) }

    pub(crate) fn remaining(self, start: Timestamp, now: Timestamp) -> Option<Duration> { (self.start(now) == start).then(|| self.0.saturating_sub(now.duration_since(start).unsigned_abs())) }

    pub(crate) fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [CAPTURES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureSchedule {
    anchor: Timestamp,
    every: Interval,
    within: Duration,
    keep: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    pub started: Timestamp,
    pub completed: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReview {
    pub schedule: CaptureSchedule,
    pub state: AlertState,
    pub missed: Option<Timestamp>,
    next: Timestamp,
}

impl CaptureSchedule {
    pub fn new(anchor: Timestamp, every: Duration, within: Duration, keep: Duration) -> Result<Self, InvalidSetting> { Ok(Self { anchor, every: every.try_into()?, within, keep }) }

    #[must_use]
    pub fn review(self, former: Option<CaptureReview>, captures: Option<impl IntoIterator<Item = Capture>>, through: Timestamp) -> CaptureReview {
        let enrolled = || CaptureReview { schedule: self, state: AlertState::Undetermined, missed: None, next: self.every.next_from(self.anchor, through) };
        let former = former.filter(|review| review.schedule == self).unwrap_or_else(enrolled);
        let unresolved = former.missed.filter(|_| former.state != AlertState::Clear);
        let judged = captures.and_then(|captures| {
            let slots = captures.into_iter().map(|capture| (self.every.start_from(self.anchor, capture.started), capture.completed));
            let (starts, completions): (BTreeSet<_>, BTreeSet<_>) = slots.unzip();
            let (newest, latest) = (starts.last().copied(), completions.last().copied());
            let deadline = through.checked_sub(self.within).ok().filter(|_| latest.is_none_or(|completed| completed <= through))?;
            let due = self.every.start_from(self.anchor, deadline);
            let retained = latest.and_then(|completed| completed.checked_sub(self.keep).ok()).map_or(former.next, |oldest| former.next.max(self.every.next_from(self.anchor, oldest)));
            let skipped = iter::successors(Some(due), |start| self.every.preceding(*start)).take_while(|start| *start >= retained).find(|start| !starts.contains(start));
            let missing = unresolved.filter(|start| newest < Some(*start)).or(skipped);
            let is_unproven = newest.is_none() && due < former.next;
            Some(CaptureReview { state: AlertState::decided(missing.is_some(), is_unproven), missed: missing.or(unresolved), next: former.next.max(self.every.following(due)), ..former })
        });
        judged.unwrap_or(CaptureReview { state: AlertState::Undetermined, missed: unresolved, ..former })
    }
}
