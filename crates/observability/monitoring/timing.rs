use core::{fmt, time::Duration};

#[cfg(feature = "probes")]
use jiff::Timestamp;
use jiff::{Span, SpanRelativeTo, fmt::StdFmtWrite, fmt::friendly::SpanPrinter};
#[cfg(feature = "probes")]
use serde::Serialize;

#[cfg(feature = "probes")]
use crate::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(feature = "probes")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Interval(Duration);

#[cfg(feature = "probes")]
impl Interval {
    pub(crate) fn new(length: Duration) -> Result<Self, InvalidSetting> { (!length.is_zero()).then_some(Self(length)).ok_or_else(|| InvalidSetting::new("interval", "is zero")) }

    pub(crate) fn start(self, time: Timestamp) -> Timestamp {
        let length = self.0.as_nanos().cast_signed();
        Timestamp::from_nanosecond(time.as_nanosecond().div_euclid(length) * length).unwrap_or(Timestamp::MIN)
    }

    pub(crate) fn remaining(self, start: Timestamp, now: Timestamp) -> Option<Duration> { (self.start(now) == start).then(|| self.0.saturating_sub(now.duration_since(start).unsigned_abs())) }

    pub(crate) fn count(self, window: Duration) -> u32 { u32::try_from(window.as_nanos() / self.0.as_nanos()).unwrap_or(u32::MAX) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_duration(text: &str) -> Option<Duration> { text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).and_then(Duration::try_from).ok() }

pub(crate) fn format_duration(length: Duration) -> impl fmt::Display { fmt::from_fn(move |out| SpanPrinter::new().print_unsigned_duration(&length, StdFmtWrite(out)).map_err(|_| fmt::Error)) }
