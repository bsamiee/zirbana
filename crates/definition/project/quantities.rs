use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo};
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_service_manager::supervision::Period;

use crate::errors::InvalidValue;

// --- [VALUES] --------------------------------------------------------------------------

const DURATION: &str = "a span of time above zero in whole microseconds, with no month or year";

const INTERVAL: &str =
    "a time between runs that a day or a week repeats, so that no restart moves it: whole minutes that divide a day, such as `15m` or `6h`, or whole hours that divide a week, such as `7d`";

const DAYS: &str = "a span of whole days above zero, with no month or year";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(description = "Positive duration with microsecond precision. Accepts compact values such as `2d`, `30s`, and `1h 30m`, as well as ISO 8601 values such as \
    `PT30S`. A day is 24 hours. Use fixed units such as days or hours.")]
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
#[schemars(description = "Time between two runs that every day or every week repeats, so that no restart moves it. Accepts whole minutes that divide a day, such as `15m` and `6h`, \
    and whole hours that divide a week, such as `7d`.")]
#[schemars(with = "String")]
#[display("{}", Duration::from(*self))]
pub struct Interval(pub Period);

impl From<Interval> for Duration {
    fn from(Interval(period): Interval) -> Self { Self(SignedDuration::from_mins(period.minutes().get().into())) }
}

impl FromStr for Interval {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let length = length(s, INTERVAL)?;
        let minutes = u16::try_from(length.as_mins()).ok().filter(|&minutes| SignedDuration::from_mins(minutes.into()) == length);
        minutes.and_then(NonZero::new).and_then(Period::from_mins).map(Self).ok_or_else(|| InvalidValue::new(INTERVAL, s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Positive duration in whole 24-hour days, for policies such as bucket expiration.")]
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
#[schemars(description = "Positive byte count. Accepts bytes or SI and IEC units such as `50 MB` and `8GiB`.")]
#[schemars(with = "String")]
pub struct Size(pub NonZero<u64>);

impl FromStr for Size {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidValue::new("a size above zero: a count of bytes, or a number and an SI or IEC unit", s);
        let ByteSize(bytes) = s.trim_matches([' ', '\t']).parse().map_err(|_| refused())?;
        NonZero::new(bytes).filter(|bytes| *bytes < NonZero::<u64>::MAX).map(Self).ok_or_else(refused)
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
