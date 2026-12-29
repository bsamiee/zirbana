use core::{fmt, time::Duration};

use jiff::{Span, SpanRelativeTo, Timestamp, fmt::StdFmtWrite, fmt::friendly::SpanPrinter};
use serde::{Deserialize, Serialize};

use crate::InvalidSetting;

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
    pub(crate) fn start_from(self, anchor: Timestamp, time: Timestamp) -> Timestamp { Timestamp::from_nanosecond(time.as_nanosecond() - self.remainder(anchor, time)).unwrap_or(Timestamp::MIN) }

    pub(crate) fn next_from(self, anchor: Timestamp, time: Timestamp) -> Timestamp { Timestamp::from_nanosecond(time.as_nanosecond() + self.remainder(time, anchor)).unwrap_or(Timestamp::MAX) }

    pub(crate) fn preceding(self, start: Timestamp) -> Option<Timestamp> { start.checked_sub(self.0).ok() }

    pub(crate) fn following(self, start: Timestamp) -> Timestamp { start.checked_add(self.0).unwrap_or(Timestamp::MAX) }

    fn remainder(self, from: Timestamp, to: Timestamp) -> i128 { to.duration_since(from).as_nanos().rem_euclid(self.0.as_nanos().cast_signed()) }
}

#[cfg(feature = "probes")]
impl Interval {
    pub(crate) fn start(self, time: Timestamp) -> Timestamp { self.start_from(Timestamp::UNIX_EPOCH, time) }

    pub(crate) fn remaining(self, start: Timestamp, now: Timestamp) -> Option<Duration> { (self.start(now) == start).then(|| self.0.saturating_sub(now.duration_since(start).unsigned_abs())) }

    pub(crate) fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_duration(text: &str) -> Option<Duration> { text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).ok() }

pub(crate) fn format_duration(length: Duration) -> impl fmt::Display { fmt::from_fn(move |out| SpanPrinter::new().print_unsigned_duration(&length, StdFmtWrite(out)).map_err(|_| fmt::Error)) }
