use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{RoundMode, SignedDuration, SignedDurationRound, Span, SpanRelativeTo, Unit};
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Refusal, Rule};

// --- [MODELS] --------------------------------------------------------------------------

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
    #[expect(clippy::expect_used, reason = "A duration jiff read from a span lies far inside the seconds an `i64` counts, so its ceiling stays in range")]
    pub fn seconds(self) -> i64 { self.0.round(SignedDurationRound::new().smallest(Unit::Second).mode(RoundMode::Ceil)).expect("a span's whole seconds").as_secs() }
}

impl FromStr for Duration {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { length(s, Rule::Duration).map(Self) }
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
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const DAY: u64 = 86_400;
        let length = length(s, Rule::Days)?.unsigned_abs();
        let whole = (length.subsec_nanos() == 0 && length.as_secs().is_multiple_of(DAY)).then_some(length.as_secs() / DAY);
        whole.and_then(NonZero::new).map(Self).ok_or_else(|| Refusal::Value { rule: Rule::Days, found: s.to_owned() })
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
        match s.parse::<ByteSize>() {
            Ok(ByteSize(u64::MAX)) if s.trim_end_matches(['b', 'B']).trim_end().parse::<u64>() != Ok(u64::MAX) => Err(refused()),
            Ok(ByteSize(bytes)) => NonZero::new(bytes).map(Self).ok_or_else(refused),
            Err(_) => Err(refused()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn length(text: &str, rule: Rule) -> Result<SignedDuration, Refusal> {
    match text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())) {
        Ok(length) if length.is_positive() && length.subsec_nanos() % 1_000 == 0 => Ok(length),
        Ok(_) | Err(_) => Err(Refusal::Value { rule, found: text.to_owned() }),
    }
}
