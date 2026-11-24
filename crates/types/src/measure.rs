//! Values a document writes as text with a unit, each read by the crate that owns its unit.

use bytesize::ByteSize;
use jiff::{Span, SpanFieldwise};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::Refusal;

/// A span of time above zero, as jiff reads text: its friendly form (`'2d'`, `'30s'`, `'1h 30m'`) or ISO 8601 (`'PT30S'`).
///
/// Held fieldwise, as written: `'2d'` and `'48h'` are two values, since a calendar day is not always 24 hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "Span")]
#[schemars(with = "String")]
pub struct Duration(SpanFieldwise);

impl TryFrom<Span> for Duration {
    type Error = Refusal;

    fn try_from(value: Span) -> Result<Self, Self::Error> {
        let found = value.fieldwise();
        value.is_positive().then_some(Self(found)).ok_or(Refusal::Duration { found })
    }
}

impl From<Duration> for Span {
    fn from(Duration(span): Duration) -> Self { span.0 }
}

/// A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "ByteSize")]
#[schemars(with = "String")]
pub struct Size(ByteSize);

impl TryFrom<ByteSize> for Size {
    type Error = Refusal;

    fn try_from(value: ByteSize) -> Result<Self, Self::Error> { (value.as_u64() > 0).then_some(Self(value)).ok_or(Refusal::Size { found: value }) }
}

impl From<Size> for ByteSize {
    fn from(Size(size): Size) -> Self { size }
}
