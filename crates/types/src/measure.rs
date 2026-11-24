//! Values a document writes as text with a unit, each read by the crate that owns its unit.

use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{Span, SpanFieldwise};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::{Refusal, Rule};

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

/// A size above zero, as bytesize reads text: a count of bytes, or a number and a unit, SI (`'50 MB'`) or IEC (`'8GiB'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
pub struct Size(NonZero<u64>);

impl TryFrom<ByteSize> for Size {
    type Error = Refusal;

    fn try_from(value: ByteSize) -> Result<Self, Self::Error> { NonZero::new(value.as_u64()).map(Self).ok_or_else(|| Refusal::Value { rule: Rule::Size, found: value.to_string() }) }
}

impl FromStr for Size {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: Rule::Size, found: s.to_owned() };
        // bytesize 2.7.0 holds a count past `u64::MAX` as `u64::MAX` (`parse.rs:22-26`), and no unit past a byte divides that odd number,
        // so `u64::MAX` is a count of bytes as written or one bytesize could not hold.
        match (s.parse::<ByteSize>().map(|size| size.as_u64()), s.trim_end_matches(['b', 'B']).trim_end().parse::<u64>()) {
            (Ok(u64::MAX), Err(_)) | (Err(_), Ok(_) | Err(_)) => Err(refused()),
            (Ok(bytes), Ok(_) | Err(_)) => NonZero::new(bytes).map(Self).ok_or_else(refused),
        }
    }
}
