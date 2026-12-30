use core::cmp::Ordering;
use core::fmt;
use core::num::NonZero;
use core::str::FromStr;

use itertools::Itertools;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, derive_more::Display, schemars::JsonSchema)]
#[schemars(with = "String", inline, extend("pattern" = "^[A-Z]{3}$", "examples" = ["USD"]))]
#[display("{}", _0.code())]
pub struct Currency(iso_currency::Currency);

impl Currency {
    pub const USD: Self = Self(iso_currency::Currency::USD);
}

impl FromStr for Currency {
    type Err = InvalidCurrency;

    fn from_str(code: &str) -> Result<Self, InvalidCurrency> { iso_currency::Currency::from_code(code).map(Self).ok_or_else(|| InvalidCurrency { code: code.to_owned() }) }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{code}` is no currency by its ISO 4217 code, such as `USD`")]
pub struct InvalidCurrency {
    pub code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[schemars(rename = "RatePeriod", description = "Period of an amount. A month has 730 hours, and a year has twelve months.")]
pub enum Period {
    Second,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Period {
    #[must_use]
    pub const fn seconds(self) -> u64 {
        match self {
            Self::Second => 1,
            Self::Hour => 3_600,
            Self::Day => 24 * Self::Hour.seconds(),
            Self::Week => 7 * Self::Day.seconds(),
            Self::Month => 730 * Self::Hour.seconds(),
            Self::Year => 12 * Self::Month.seconds(),
        }
    }
}

// --- [RATES]

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "Tariff", into = "Tariff")]
#[schemars(with = "Tariff", description = "What something costs over time.")]
pub struct Rate {
    currency: Currency,
    per: Period,
    running: Amount,
    monthly: Amount,
}

impl Rate {
    const DIGITS: u32 = 9;

    pub fn new(amount: Decimal, currency: Currency, per: Period) -> Result<Self, InvalidAmount> {
        let spread = Amount { value: amount, seconds: per.seconds() };
        (amount >= Decimal::ZERO).then_some(Self { currency, per, running: spread, monthly: spread }).ok_or(InvalidAmount { amount })
    }

    pub fn capped(self, monthly: Decimal) -> Result<Self, InvalidAmount> {
        let Self { monthly: cap, .. } = Self::new(monthly, self.currency, Period::Month)?;
        Ok(Self { monthly: if cap.compare(self.monthly).is_lt() { cap } else { self.monthly }, ..self })
    }

    #[must_use]
    pub const fn currency(self) -> Currency { self.currency }

    #[must_use]
    pub fn over(self, period: Period) -> Decimal { self.amount(period).over(period.seconds()) }

    #[must_use]
    pub fn hourly(self) -> Decimal { self.over(Period::Hour).round_dp(Self::DIGITS).normalize() }

    fn whole_month(self) -> Option<Decimal> { self.monthly.compare(self.running).is_lt().then(|| self.over(Period::Month)) }

    const fn amount(self, period: Period) -> Amount {
        match period {
            Period::Second | Period::Hour | Period::Day | Period::Week => self.running,
            Period::Month | Period::Year => self.monthly,
        }
    }

    pub fn sum(rates: impl IntoIterator<Item = Result<Self, Unrated>>) -> Result<Self, Unrated> {
        rates.into_iter().reduce(|total, rate| total?.plus(rate?)).unwrap_or_else(|| Err(Unrated::Unknown(Vec::new())))
    }

    pub fn plus(self, other: Self) -> Result<Self, Unrated> { (self.currency == other.currency).then(|| self.joined(other)).ok_or(Unrated::Currencies(self.currency, other.currency)) }

    #[must_use]
    pub fn by_currency(rates: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let totals = rates.into_iter().into_grouping_map_by(|rate| rate.currency).reduce(|total, _, rate| total.joined(rate));
        totals.into_values().sorted_by_key(|total| total.currency).collect()
    }

    fn joined(self, other: Self) -> Self {
        let per = Some(self.per).filter(|per| *per == other.per).unwrap_or(Period::Hour);
        Self { per, running: self.running.plus(other.running), monthly: self.monthly.plus(other.monthly), ..self }
    }

    #[must_use]
    pub fn times(self, count: u64) -> Self { self.each(|amount| Amount { value: amount.scaled(count), ..amount }) }

    #[must_use]
    pub fn split(self, parts: NonZero<u32>) -> Self { self.each(|amount| Amount { seconds: amount.seconds.saturating_mul(NonZero::<u64>::from(parts).get()), ..amount }) }

    fn each(self, change: impl Fn(Amount) -> Amount) -> Self { Self { running: change(self.running), monthly: change(self.monthly), ..self } }

    #[must_use]
    pub fn count_within(self, limit: Self) -> Option<u64> {
        let [each, limited] = [self, limit].map(|rate| rate.amount(limit.per));
        let count = || limited.scaled(each.seconds).checked_div(each.scaled(limited.seconds)).and_then(|count| count.to_u64()).unwrap_or(u64::MAX);
        (self.currency == limit.currency).then(count)
    }
}

impl PartialEq for Rate {
    fn eq(&self, other: &Self) -> bool { self.partial_cmp(other) == Some(Ordering::Equal) }
}

impl Eq for Rate {}

impl PartialOrd for Rate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match [self.running.compare(other.running), self.monthly.compare(other.monthly)] {
            _ if self.currency != other.currency => None,
            [running, monthly] if running == monthly => Some(running),
            [Ordering::Equal, order] | [order, Ordering::Equal] => Some(order),
            [Ordering::Less | Ordering::Greater, _] => None,
        }
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { currency, per, .. } = self;
        let rounded = |amount: Decimal| amount.round_dp(Self::DIGITS).normalize();
        write!(out, "{} {currency} per {per}", rounded(self.over(*per)))?;
        self.whole_month().iter().try_for_each(|amount| write!(out, ", {} {currency} for a whole month", rounded(*amount)))
    }
}

#[derive(Debug, Clone, Copy)]
struct Amount {
    value: Decimal,
    seconds: u64,
}

impl Amount {
    fn over(self, seconds: u64) -> Decimal { self.scaled(seconds) / Decimal::from(self.seconds) }

    fn scaled(self, count: u64) -> Decimal { self.value.saturating_mul(count.into()) }

    fn plus(self, other: Self) -> Self {
        let seconds = (self.seconds / gcd(self.seconds, other.seconds)).saturating_mul(other.seconds);
        Self { value: self.scaled(seconds / self.seconds).saturating_add(other.scaled(seconds / other.seconds)), seconds }
    }

    fn compare(self, other: Self) -> Ordering { self.scaled(other.seconds).cmp(&other.scaled(self.seconds)) }
}

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Tariff {
    #[serde(serialize_with = "rust_decimal::serde::float::serialize")]
    #[schemars(with = "f64", extend("minimum" = 0), description = "Amount in `currency`.")]
    amount: Decimal,
    #[schemars(description = "Currency in which the supplier states its prices, such as `USD`.")]
    currency: Currency,
    per: Period,
    #[serde(skip_deserializing, serialize_with = "rust_decimal::serde::float_option::serialize", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<f64>", description = "Amount for a whole month, where a cap makes it less than the hours add up to.")]
    monthly: Option<Decimal>,
}

impl TryFrom<Tariff> for Rate {
    type Error = InvalidAmount;

    fn try_from(Tariff { amount, currency, per, .. }: Tariff) -> Result<Self, InvalidAmount> { Self::new(amount, currency, per) }
}

impl From<Rate> for Tariff {
    fn from(rate: Rate) -> Self { Self { amount: rate.over(rate.per).normalize(), currency: rate.currency, per: rate.per, monthly: rate.whole_month().map(|amount| amount.normalize()) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{amount} is no price, as it is below zero")]
pub struct InvalidAmount {
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unrated {
    #[error("no price is known{}", fmt::from_fn(|out| if _0.is_empty() { Ok(()) } else { write!(out, ". {}", _0.iter().format(". ")) }))]
    Unknown(Vec<String>),
    #[error(transparent)]
    Invalid(#[from] InvalidAmount),
    #[error("it is charged by size, and nobody stated one")]
    Unsized,
    #[error("it is charged by what is read, written or sent, which nobody knows beforehand")]
    Metered,
    #[error("it is paid ahead for one of {_0} terms, and the order names none")]
    Terms(usize),
    #[error("its parts are charged in {_0} and in {_1}")]
    Currencies(Currency, Currency),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn gcd(left: u64, right: u64) -> u64 { if right == 0 { left } else { gcd(right, left % right) } }
