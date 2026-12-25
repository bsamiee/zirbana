use core::time::Duration;

use jiff::{Span, SpanRelativeTo};
use serde::{Deserialize, Serialize};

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

    fn try_from(span: Span) -> Result<Self, Self::Error> {
        match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Err(_calendar) => Err(DurationError::Calendar(span)),
            Ok(length) if !length.is_positive() => Err(DurationError::NotPositive(span)),
            Ok(length) if length.unsigned_abs() > Self::MAX.0 => Err(DurationError::Unbounded(span)),
            Ok(length) => Self::new(length.unsigned_abs()).ok_or(DurationError::PartialMicrosecond(span)),
        }
    }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum DurationError {
    #[error("`{0:#}` has no fixed length, because it counts months or years")]
    Calendar(Span),
    #[error("`{0:#}` is not above zero")]
    NotPositive(Span),
    #[error("`{0:#}` holds a part of a microsecond")]
    PartialMicrosecond(Span),
    #[error("`{0:#}` is longer than a thousand years")]
    Unbounded(Span),
}
