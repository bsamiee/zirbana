use core::num::NonZero;
use core::str::FromStr;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana_service_manager::supervision::Period;

use crate::errors::InvalidValue;

// --- [VALUES] --------------------------------------------------------------------------

const DURATION: &str = "a time above zero such as `30s`, `1h 30m` or `2d`, in units from weeks to microseconds";

const INTERVAL: &str =
    "a time between runs that a day or a week repeats, so that no restart moves it: whole minutes that divide a day, such as `15m` or `6h`, or whole hours that divide a week, such as `7d`";

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! thousandths {
    ($($(#[$attribute:meta])* $name:ident($range:expr, $expected:literal);)+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
        $(#[$attribute])*
        #[schemars(with = "f64", extend("multipleOf" = 0.001))]
        #[serde(try_from = "f64")]
        #[display("{}", f64::from(*self))]
        pub struct $name(NonZero<u32>);

        impl $name {
            #[must_use]
            pub fn from_thousandths(count: u32) -> Option<Self> { NonZero::new(count).filter(|count| $range.contains(&count.get())).map(Self) }

            #[must_use]
            pub const fn thousandths(self) -> NonZero<u32> { self.0 }
        }

        impl TryFrom<f64> for $name {
            type Error = InvalidValue;

            fn try_from(count: f64) -> Result<Self, Self::Error> {
                let scaled = Decimal::try_from(count).ok().and_then(|count| count.checked_mul(Decimal::ONE_THOUSAND));
                let thousandths = scaled.filter(Decimal::is_integer).and_then(|value| u32::try_from(value).ok());
                thousandths.and_then(Self::from_thousandths).ok_or_else(|| InvalidValue::new($expected, count.to_string()))
            }
        }

        impl From<$name> for f64 {
            fn from(value: $name) -> Self { Self::from(value.0.get()) / 1000.0 }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let thousandths = self.0.get();
                if thousandths.is_multiple_of(1000) { serializer.serialize_u32(thousandths / 1000) } else { serializer.serialize_f64((*self).into()) }
            }
        }
    )+};
}

thousandths! {
    #[schemars(description = "CPUs from 0.01 up, whole or in thousandths, such as `2` or `0.5`.", extend("minimum" = 0.01))]
    Cpus(10.., "a number of CPUs from 0.01 up with three decimals at most, such as `2` or `0.5`");
    #[schemars(description = "Compute units of Neon from 0.25 up, such as `0.25` or `2`. A unit has about 4 GB of memory with the CPU that goes with it.", extend("minimum" = 0.25))]
    ComputeUnits(250.., "a number of compute units from 0.25 up with three decimals at most, such as `0.25` or `2`");
}

impl From<NonZero<u16>> for Cpus {
    fn from(whole: NonZero<u16>) -> Self { Self(NonZero::<u32>::from(whole).saturating_mul(const { NonZero::new(1000).unwrap() })) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display)]
#[schemars(description = "Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours.")]
#[schemars(with = "String")]
#[display("{_0:#}")]
pub struct Duration(SignedDuration);

impl Duration {
    #[must_use]
    pub const fn from_secs(count: NonZero<u32>) -> Self { Self(SignedDuration::from_secs(count.get() as i64)) }

    #[must_use]
    pub const fn seconds(self) -> i64 { self.0.as_secs().saturating_add((self.0.subsec_nanos() > 0) as i64) }

    fn held(length: SignedDuration) -> Option<Self> {
        let is_readable = Span::try_from(length).is_ok();
        (is_readable && length.is_positive() && length.subsec_nanos() % 1_000 == 0).then_some(Self(length))
    }
}

impl FromStr for Duration {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let length = text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours()));
        length.ok().and_then(Self::held).ok_or_else(|| InvalidValue::new(DURATION, text))
    }
}

impl TryFrom<core::time::Duration> for Duration {
    type Error = InvalidValue;

    fn try_from(value: core::time::Duration) -> Result<Self, Self::Error> { SignedDuration::try_from(value).ok().and_then(Self::held).ok_or_else(|| InvalidValue::new(DURATION, format!("{value:?}"))) }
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
    fn from(Interval(period): Interval) -> Self { Self(SignedDuration::from_mins(period.minutes().into())) }
}

impl FromStr for Interval {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let length = text.parse::<Duration>().ok();
        let interval = length.and_then(|Duration(length)| u16::try_from(length.as_mins()).ok()).and_then(Period::from_mins).map(Self);
        interval.filter(|&interval| length == Some(interval.into())).ok_or_else(|| InvalidValue::new(INTERVAL, text))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Whole days from 1 to 65535, such as `30d`. A day is 24 hours, so `720h` and `P30D` state the same.")]
#[schemars(with = "String")]
#[display("{_0}d")]
pub struct Days(pub NonZero<u16>);

impl From<Days> for Duration {
    fn from(Days(count): Days) -> Self { Self(SignedDuration::from_hours(24 * i64::from(count.get()))) }
}

impl FromStr for Days {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidValue::new("a whole number of days from 1 to 65535, such as `30d`", text);
        let Duration(length) = text.parse().map_err(|_| refused())?;
        let days = length.as_hours() / 24;
        let count = u16::try_from(days).ok().filter(|_| length == SignedDuration::from_hours(days * 24));
        count.and_then(NonZero::new).map(Self).ok_or_else(refused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From)]
#[schemars(description = "Bytes above zero and below 8 EiB, as a plain count or with an SI or IEC unit such as `50 MB` or `8GiB`.")]
#[schemars(with = "String")]
pub struct Size(pub NonZero<u64>);

impl FromStr for Size {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || InvalidValue::new("a size above zero and below 8 EiB, such as `50 MB` or `8GiB`", text);
        let ByteSize(bytes) = text.parse().map_err(|_| refused())?;
        NonZero::new(bytes).filter(|bytes| i64::try_from(bytes.get()).is_ok()).map(Self).ok_or_else(refused)
    }
}
