use core::time::Duration;

use jiff::{SignedDuration, Span, SpanRelativeTo};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema), schemars(with = "String"))]
pub struct PositiveDuration(Duration);

impl PositiveDuration {
    const MOST: Duration = Duration::from_micros(i64::MAX.cast_unsigned());
    pub const MAX: Self = Self(Self::MOST);

    #[must_use]
    pub const fn new(length: Duration) -> Option<Self> {
        match length {
            Duration::ZERO => None,
            _ if length.subsec_nanos().is_multiple_of(1_000) && length.as_micros() <= Self::MOST.as_micros() => Some(Self(length)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> Duration { self.0 }

    #[must_use]
    pub const fn week() -> Self { Self(Duration::from_hours(7 * 24)) }
}

impl Serialize for PositiveDuration {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        SignedDuration::try_from(self.0).map_err(serde::ser::Error::custom)?.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PositiveDuration {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let span = Span::deserialize(deserializer)?;
        match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) if !length.is_positive() => Err(serde::de::Error::custom(format_args!("`{span:#}` is not above zero"))),
            Ok(length) if length.unsigned_abs() > Self::MOST => Err(serde::de::Error::custom(format_args!("`{span:#}` exceeds {} microseconds", Self::MOST.as_micros()))),
            Ok(length) => Self::new(length.unsigned_abs()).ok_or_else(|| serde::de::Error::custom(format_args!("`{span:#}` holds a part of a microsecond"))),
            Err(source) => Err(serde::de::Error::custom(format_args!("`{span:#}` has no fixed length: {source}"))),
        }
    }
}
