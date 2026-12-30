use core::num::NonZero;

use jiff::fmt::friendly::{Designator, Spacing, SpanPrinter};
use jiff::{SignedDuration, Span, SpanRelativeTo};
use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

cfg_select! {
    feature = "client" => {
        mod retirement;
        mod tables;

        pub(crate) use self::retirement::{Retirement, drop_retired};
        pub use self::retirement::{retire, retiring};
        pub use self::tables::Refusal;
        pub(crate) use self::tables::Table;
    }
    _ => {}
}

// --- [VALUES] --------------------------------------------------------------------------

const PRINTER: SpanPrinter = SpanPrinter::new().designator(Designator::Verbose).spacing(Spacing::BetweenUnitsAndDesignators);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALENDAR]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "String", description = "Span of the calendar in UTC, in whole hours, days and weeks or in whole months and years, such as `12 hours` or `1 \
    month`.", extend("examples" = ["1 month"])))]
#[serde(try_from = "Span", into = "Span")]
#[display("{}", PRINTER.span_to_string(&Span::from(*self)))]
pub struct CalendarSpan(Length);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Length {
    Hours(i32),
    Months(i32),
}

impl TryFrom<Span> for CalendarSpan {
    type Error = InvalidSpan;

    fn try_from(span: Span) -> Result<Self, InvalidSpan> {
        let length = match span.to_duration(SpanRelativeTo::days_are_24_hours()) {
            Ok(length) => {
                let hours = Some(length.as_hours()).filter(|&hours| SignedDuration::from_hours(hours) == length);
                hours.and_then(|hours| Span::new().try_hours(hours).ok()).filter(Span::is_positive).map(|hours| Length::Hours(hours.get_hours()))
            }
            Err(_) => {
                let months = span.years(0).months(0).is_zero().then(|| i64::from(span.get_years()) * 12 + i64::from(span.get_months()));
                months.and_then(|months| Span::new().try_months(months).ok()).filter(Span::is_positive).map(|months| Length::Months(months.get_months()))
            }
        };
        length.map(Self).ok_or_else(|| InvalidSpan(PRINTER.span_to_string(&span)))
    }
}

impl From<CalendarSpan> for Span {
    fn from(CalendarSpan(length): CalendarSpan) -> Self {
        match length {
            Length::Hours(hours) => Self::new().hours(hours),
            Length::Months(months) => Self::new().months(months),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is neither a span of whole hours, days and weeks nor one of whole months and years, such as `12 hours` or `1 month`")]
pub struct InvalidSpan(String);

// --- [DECLARATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged, deny_unknown_fields, expecting = "expected `{ every, keep, ahead }`, either with times such as `1 month` or with whole numbers above zero")]
pub enum Partitioning {
    #[cfg_attr(feature = "schema", schemars(description = "Partitions by a time, with their bounds in UTC."))]
    Time {
        #[cfg_attr(feature = "schema", schemars(description = "Time that one partition covers, such as `1 day` or `1 month`."))]
        every: CalendarSpan,
        #[cfg_attr(feature = "schema", schemars(description = "Age at which a partition is dropped with its rows. Omit to keep all of them."))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep: Option<CalendarSpan>,
        #[cfg_attr(feature = "schema", schemars(description = "Time for which partitions exist in advance. Defaults to four partitions, and to two days at least."))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ahead: Option<CalendarSpan>,
    },
    #[cfg_attr(feature = "schema", schemars(description = "Partitions by a growing number."))]
    Count {
        #[cfg_attr(feature = "schema", schemars(description = "How many numbers one partition covers."))]
        every: NonZero<u64>,
        #[cfg_attr(feature = "schema", schemars(description = "How far behind the newest rows a partition is dropped with its rows. Omit to keep all of them."))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep: Option<NonZero<u64>>,
        #[cfg_attr(feature = "schema", schemars(description = "How many numbers partitions cover in advance. Defaults to four partitions."))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ahead: Option<NonZero<u64>>,
    },
}
