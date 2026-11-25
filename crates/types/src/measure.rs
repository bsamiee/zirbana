//! Values a document writes as text with a unit, each read by the crate that owns its unit.

use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::{Refusal, Rule};

/// A span of time above zero, as jiff reads text: its friendly form (`'2d'`, `'30s'`, `'1h 30m'`) or ISO 8601 (`'PT30S'`).
///
/// A day counts 24 hours, so `'2d'` and `'48h'` are one length, and a month or a year, whose length no count of days fixes, is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::AsRef)]
#[serde(try_from = "Span")]
#[schemars(with = "String")]
pub struct Duration(pub(crate) SignedDuration);

impl TryFrom<Span> for Duration {
    type Error = Refusal;

    fn try_from(value: Span) -> Result<Self, Self::Error> {
        match value.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if length.is_positive() => Ok(Self(length)),
            Ok(_) | Err(_) => Err(Refusal::Value { rule: Rule::Duration, found: format!("{value:#}") }),
        }
    }
}

impl Duration {
    /// That many days of 24 hours, a length a field states as its default.
    #[must_use]
    pub const fn days(count: NonZero<u16>) -> Self { Self(SignedDuration::from_hours(24 * count.get() as i64)) }

    /// Its length in whole seconds, rounded up, which Docker's stop timeout, launchd's `ExitTimeOut`, and systemd's `TimeoutStopSec=` count
    /// (decision 220).
    ///
    /// jiff's `SignedDuration::round` rounds up only as a `Result`, for an overflow no time a `Span` holds reaches.
    #[must_use]
    pub fn seconds(self) -> i64 { self.0.as_secs().saturating_add(i64::from(self.0.subsec_nanos() > 0)) }
}

/// A time of whole days above zero, read as a duration is and counted in days, as `expire` of a bucket holds it (decision 467).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "Span")]
#[schemars(with = "String")]
pub struct Days(pub NonZero<u64>);

impl TryFrom<Span> for Days {
    type Error = Refusal;

    fn try_from(value: Span) -> Result<Self, Self::Error> {
        let refused = || Refusal::Value { rule: Rule::Days, found: format!("{value:#}") };
        match value.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if length.is_positive() && length.subsec_nanos() == 0 && length.as_secs() % 86_400 == 0 => NonZero::new(length.as_secs().unsigned_abs() / 86_400).map(Self).ok_or_else(refused),
            Ok(_) | Err(_) => Err(refused()),
        }
    }
}

/// A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
pub struct Size(pub NonZero<u64>);

impl FromStr for Size {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: Rule::Size, found: s.to_owned() };
        // bytesize 2.7.0 holds a count past `u64::MAX` as `u64::MAX` (`parse.rs:22-26`), and no unit past a byte divides that odd number,
        // so `u64::MAX` is a count of bytes as written or one bytesize could not hold.
        match s.parse::<ByteSize>().map(|size| size.as_u64()) {
            Ok(u64::MAX) if s.trim_end_matches(['b', 'B']).trim_end().parse::<u64>() != Ok(u64::MAX) => Err(refused()),
            Ok(bytes) => NonZero::new(bytes).map(Self).ok_or_else(refused),
            Err(_) => Err(refused()),
        }
    }
}
