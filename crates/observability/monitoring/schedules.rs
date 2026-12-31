use core::time::Duration;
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
    fn slot(self, anchor: Timestamp, time: Timestamp) -> i128 { time.duration_since(anchor).as_nanos().div_euclid(self.0.as_nanos().cast_signed()) }

    fn begin(self, anchor: Timestamp, slot: i128) -> Timestamp {
        Timestamp::from_nanosecond(anchor.as_nanosecond() + slot * self.0.as_nanos().cast_signed()).unwrap_or(if slot < 0 { Timestamp::MIN } else { Timestamp::MAX })
    }
}

#[cfg(feature = "probes")]
impl Interval {
    pub(crate) fn start(self, time: Timestamp) -> Timestamp { self.begin(Timestamp::UNIX_EPOCH, self.slot(Timestamp::UNIX_EPOCH, time)) }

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

    pub fn review(self, former: Option<CaptureReview>, captures: Option<impl IntoIterator<Item = Capture>>, through: Timestamp) -> CaptureReview {
        let Self { anchor, every, within, keep } = self;
        let (slot, upcoming, start) = (|time| every.slot(anchor, time), |time| -every.slot(time, anchor), |slot| every.begin(anchor, slot));
        let enrolled = || CaptureReview { schedule: self, state: AlertState::Undetermined, missed: None, next: start(upcoming(through)) };
        let former = former.filter(|review| review.schedule == self).unwrap_or_else(enrolled);
        let unresolved = former.missed.filter(|_| former.state != AlertState::Clear);
        let judged = captures.and_then(|captures| {
            let (starts, completions): (BTreeSet<_>, BTreeSet<_>) = captures.into_iter().map(|capture| (slot(capture.started), capture.completed)).unzip();
            let (newest, latest) = (starts.last(), completions.last());
            let due = slot(through.checked_sub(within).ok().filter(|_| latest.is_none_or(|completed| *completed <= through))?);
            let next = slot(former.next);
            let retained = latest.and_then(|completed| completed.checked_sub(keep).ok()).map_or(next, |oldest| next.max(upcoming(oldest)));
            let skipped = (retained..=due).rev().find(|slot| !starts.contains(slot)).map(start);
            let missing = unresolved.filter(|missed| newest < Some(&slot(*missed))).or(skipped);
            let state = AlertState::decided(missing.is_some(), newest.is_none() && due < next);
            Some(CaptureReview { state, missed: missing.or(unresolved), next: start(next.max(due + 1)), ..former })
        });
        judged.unwrap_or(CaptureReview { state: AlertState::Undetermined, missed: unresolved, ..former })
    }
}
