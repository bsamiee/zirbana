use core::num::NonZero;

use bytesize::ByteSize;
use jiff::{SignedDuration, Span, SpanRelativeTo};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana_service_manager::supervision::Period;

use crate::errors::InvalidValue;
use crate::names::parsed;

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! thousandths {
    ($($(#[$attribute:meta])* $name:ident($range:expr, $expected:literal);)+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
        $(#[$attribute])*
        #[schemars(with = "f64", extend("multipleOf" = 0.001))]
        #[serde(try_from = "f64", into = "f64")]
        #[display("{}", f64::from(*self))]
        pub struct $name(NonZero<u32>);

        crate::Rewrite! { $name }

        impl $name {
            pub fn from_thousandths(count: u32) -> Option<Self> { NonZero::new(count).filter(|count| $range.contains(&count.get())).map(Self) }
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

#[parsed(named Self::EXPECTED, Copy, PartialOrd, Ord, derive_more::AsRef, derive_more::Display)]
#[schemars(description = "Time above zero, such as `30s`, `1h 30m` or `2d`, or in ISO 8601 such as `PT30S`. Units run from weeks to microseconds. A day is 24 hours.")]
#[display("{_0:#}")]
pub struct Duration(SignedDuration);

impl Duration {
    const EXPECTED: &str = "a time above zero such as `30s`, `1h 30m` or `2d`, in units from weeks to microseconds";

    pub const fn from_secs(count: NonZero<u32>) -> Self { Self(SignedDuration::from_secs(count.get() as i64)) }
    pub const fn seconds(self) -> i64 { self.0.as_secs().saturating_add((self.0.subsec_nanos() > 0) as i64) }

    fn read(text: &str) -> Option<Self> { text.parse::<Span>().and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours())).ok().and_then(Self::held) }

    fn held(length: SignedDuration) -> Option<Self> {
        let is_readable = Span::try_from(length).is_ok();
        (is_readable && length.is_positive() && length.subsec_nanos() % 1_000 == 0).then_some(Self(length))
    }
}

impl TryFrom<core::time::Duration> for Duration {
    type Error = InvalidValue;

    fn try_from(value: core::time::Duration) -> Result<Self, Self::Error> {
        SignedDuration::try_from(value).ok().and_then(Self::held).ok_or_else(|| InvalidValue::new(Self::EXPECTED, format!("{value:?}")))
    }
}

impl From<Duration> for core::time::Duration {
    fn from(value: Duration) -> Self { value.0.unsigned_abs() }
}

#[parsed(
    named "a time between runs that a day or a week repeats, so that no restart moves it: whole minutes that divide a day, such as `15m` or `6h`, or whole hours that divide a week, such as `7d`",
    Copy, PartialOrd, Ord, derive_more::Display
)]
#[schemars(description = "Time between two runs that every day or every week repeats, so that no restart moves it. Accepts whole minutes that divide a day, such as `15m` and `6h`, \
    and whole hours that divide a week, such as `7d`.")]
#[display("{}", Duration::from(*self))]
pub struct Interval(pub Period);

impl Interval {
    fn read(text: &str) -> Option<Self> {
        let length = text.parse::<Duration>().ok()?;
        let interval = Self(Period::from_mins(u16::try_from(length.0.as_mins()).ok()?)?);
        (Duration::from(interval) == length).then_some(interval)
    }
}

impl From<Interval> for Duration {
    fn from(Interval(period): Interval) -> Self { Self(SignedDuration::from_mins(period.minutes().into())) }
}

#[parsed(named "a whole number of days from 1 to 65535, such as `30d`", Copy, PartialOrd, Ord, derive_more::Display)]
#[schemars(description = "Whole days from 1 to 65535, such as `30d`. A day is 24 hours, so `720h` and `P30D` state the same.")]
#[display("{_0}d")]
pub struct Days(pub NonZero<u16>);

impl Days {
    fn read(text: &str) -> Option<Self> {
        let length = text.parse::<Duration>().ok()?;
        let days = Self(NonZero::new(u16::try_from(length.0.as_hours() / 24).ok()?)?);
        (Duration::from(days) == length).then_some(days)
    }
}

impl From<Days> for Duration {
    fn from(Days(count): Days) -> Self { Self(SignedDuration::from_hours(24 * i64::from(count.get()))) }
}

#[parsed(named "a size above zero and below 8 EiB, such as `50 MB` or `8GiB`", Copy, PartialOrd, Ord, Hash, derive_more::From, derive_more::Display)]
#[schemars(description = "Bytes above zero and below 8 EiB, as a plain count or with an SI or IEC unit such as `50 MB` or `8GiB`.")]
pub struct Size(pub NonZero<u64>);

impl Size {
    fn read(text: &str) -> Option<Self> {
        let ByteSize(bytes) = text.parse().ok()?;
        NonZero::new(bytes).filter(|bytes| i64::try_from(bytes.get()).is_ok()).map(Self)
    }
}
