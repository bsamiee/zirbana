use core::num::NonZero;
use core::str::FromStr;

use bytesize::{ByteSize, Unit};
use jiff::{SignedDuration, Span, SpanRelativeTo};
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::InvalidValue;

// --- [VALUES] --------------------------------------------------------------------------

const DURATION: &str = "a span of time above zero in whole microseconds, with no month or year";

const DAYS: &str = "a span of whole days above zero, with no month or year";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(description = "A span of time above zero in whole microseconds, as jiff reads text: its friendly form (`'2d'`, `'30s'`, \
    `'1h 30m'`) or ISO 8601 (`'PT30S'`).\n\nA day counts 24 hours, so `'2d'` and `'48h'` are one length, a month or a year, whose length no count \
    of days fixes, is refused, and so is a part of a microsecond, which PostgreSQL's `interval` and systemd's times cannot hold.")]
#[schemars(with = "String")]
#[display("{_0:#}")]
pub struct Duration(SignedDuration);

impl Duration {
    #[must_use]
    pub const fn from_secs(count: NonZero<u32>) -> Self { Self(SignedDuration::from_secs(count.get() as i64)) }

    #[must_use]
    pub const fn from_millis(count: NonZero<u64>) -> Self { Self(SignedDuration::from_millis_i128(count.get() as i128)) }

    #[must_use]
    pub const fn from_micros(count: NonZero<u64>) -> Self { Self(SignedDuration::from_micros_i128(count.get() as i128)) }

    #[must_use]
    pub const fn seconds(self) -> i64 { self.0.as_secs().saturating_add((self.0.subsec_nanos() > 0) as i64) }
}

impl FromStr for Duration {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { length(s, DURATION).map(Self) }
}

impl TryFrom<core::time::Duration> for Duration {
    type Error = InvalidValue;

    fn try_from(value: core::time::Duration) -> Result<Self, InvalidValue> {
        SignedDuration::try_from(value)
            .ok()
            .filter(|duration| duration.is_positive() && duration.subsec_nanos() % 1_000 == 0)
            .map(Self)
            .ok_or_else(|| InvalidValue::new(DURATION, format!("{value:?}")))
    }
}

impl From<Duration> for core::time::Duration {
    fn from(value: Duration) -> Self { value.0.unsigned_abs() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "A time of whole days above zero, read as a duration is and counted in days, as `expire` of a bucket holds it.")]
#[schemars(with = "String")]
#[display("{_0}d")]
pub struct Days(pub NonZero<u64>);

impl FromStr for Days {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const DAY: u64 = 86_400;
        if let Some(days) = s.strip_suffix('d').and_then(|count| count.parse().ok()) {
            return Ok(Self(days));
        }
        let length = length(s, DAYS)?.unsigned_abs();
        let whole = (length.subsec_nanos() == 0 && length.as_secs().is_multiple_of(DAY)).then_some(length.as_secs() / DAY);
        whole.and_then(NonZero::new).map(Self).ok_or_else(|| InvalidValue::new(DAYS, s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`).")]
#[schemars(with = "String")]
pub struct Size(pub NonZero<u64>);

impl FromStr for Size {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidValue::new("a size above zero: a count of bytes, or a number and an SI or IEC unit", s);
        let written = s.trim_matches([' ', '\t']);
        let bytes = match written.parse::<ByteSize>().map_err(|_| refused())?.0 {
            u64::MAX => unsaturated(written).ok_or_else(refused)?,
            bytes => bytes,
        };
        NonZero::new(bytes).map(Self).ok_or_else(refused)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn length(text: &str, expected: &'static str) -> Result<SignedDuration, InvalidValue> {
    let parsed = text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).or_else(|_| text.parse());
    match parsed {
        Ok(length) if length.is_positive() && length.subsec_nanos() % 1_000 == 0 => Ok(length),
        Ok(_) | Err(_) => Err(InvalidValue::new(expected, text)),
    }
}

fn unsaturated(text: &str) -> Option<u64> {
    text.parse().ok().or_else(|| {
        let end = text.bytes().position(|byte| !byte.is_ascii_digit() && byte != b'.').unwrap_or(text.len());
        let (number, unit) = text.split_at(end);
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        let unit = unit.trim_start_matches([' ', '\t']);
        let factor = match unit {
            "" => Unit::Byte,
            unit => unit.parse::<Unit>().ok()?,
        }
        .bytes();
        let whole = if whole.is_empty() { 0 } else { whole.parse::<u64>().ok()? };
        let fraction = fraction.bytes().rev().fold(0, |carry, digit| (u64::from(digit - b'0') * factor + carry) / 10);
        whole.checked_mul(factor)?.checked_add(fraction)
    })
}
