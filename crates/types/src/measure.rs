use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::{Refusal, Rule};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::AsRef)]
#[schemars(description = "A span of time above zero, as jiff reads text: its friendly form (`'2d'`, `'30s'`, `'1h 30m'`) or ISO 8601 \
    (`'PT30S'`).\n\nA day counts 24 hours, so `'2d'` and `'48h'` are one length, and a month or a year, whose length no count of days fixes, is \
    refused.")]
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
    #[must_use]
    pub const fn days(count: NonZero<u16>) -> Self { Self(SignedDuration::from_hours(24 * count.get() as i64)) }

    #[must_use]
    pub fn seconds(self) -> i64 { self.0.as_secs().saturating_add(i64::from(self.0.subsec_nanos() > 0)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A time of whole days above zero, read as a duration is and counted in days, as `expire` of a bucket holds it (decision \
    467).")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(description = "A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`).")]
#[schemars(with = "String")]
pub struct Size(pub NonZero<u64>);

impl FromStr for Size {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: Rule::Size, found: s.to_owned() };
        match s.parse::<ByteSize>().map(|size| size.as_u64()) {
            Ok(u64::MAX) if s.trim_end_matches(['b', 'B']).trim_end().parse::<u64>() != Ok(u64::MAX) => Err(refused()),
            Ok(bytes) => NonZero::new(bytes).map(Self).ok_or_else(refused),
            Err(_) => Err(refused()),
        }
    }
}
