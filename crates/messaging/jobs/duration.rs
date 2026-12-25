use core::time::Duration;

use jiff::{Span, SpanRelativeTo};
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::DeserializeAs;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema), schemars(with = "String"))]
#[serde(try_from = "Span")]
pub struct PositiveDuration(#[serde(serialize_with = "jiff::fmt::serde::unsigned_duration::required::serialize")] Duration);

impl PositiveDuration {
    pub const MAX: Self = Self(Duration::from_hours(24 * 365 * 1_000));

    #[must_use]
    pub const fn new(length: Duration) -> Option<Self> {
        match length.as_micros() {
            1.. if length.as_micros() <= Self::MAX.0.as_micros() && length.subsec_nanos().is_multiple_of(1_000) => Some(Self(length)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> Duration { self.0 }

    #[must_use]
    pub const fn week() -> Self { Self(Duration::from_hours(7 * 24)) }
}

impl TryFrom<Span> for PositiveDuration {
    type Error = DurationError;

    fn try_from(span: Span) -> Result<Self, Self::Error> { fixed(span).ok().and_then(Self::new).ok_or(DurationError(span)) }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("`{0:#}` is not a span of time above zero in whole microseconds, up to a thousand years and with no month or year")]
pub struct DurationError(pub Span);

pub(crate) struct FixedLength;

impl<'de> DeserializeAs<'de, Duration> for FixedLength {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> { fixed(Span::deserialize(deserializer)?).map_err(D::Error::custom) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fixed(span: Span) -> Result<Duration, jiff::Error> { span.to_duration(SpanRelativeTo::days_are_24_hours()).and_then(Duration::try_from) }
