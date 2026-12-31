use core::cmp::Ordering;
use core::fmt;
use core::num::NonZero;
use core::str::FromStr;

use itertools::Itertools;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, serde::float, serde::float_option};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::Gap;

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
#[serde(try_from = "Stated")]
#[schemars(!try_from, deny_unknown_fields, description = "What something costs over time.")]
pub struct Rate {
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64", extend("minimum" = 0), description = "Amount in `currency`.")]
    amount: Decimal,
    #[schemars(description = "Currency in which the supplier states its prices, such as `USD`.")]
    currency: Currency,
    per: Period,
    #[serde(serialize_with = "float_option::serialize", skip_serializing_if = "Option::is_none")]
    #[schemars(skip_deserializing, with = "Option<f64>", description = "Amount for a whole month, where a cap makes it less than the hours add up to.")]
    monthly: Option<Decimal>,
}

impl Rate {
    const DIGITS: u32 = 9;

    pub fn new(amount: Decimal, currency: Currency, per: Period) -> Result<Self, InvalidAmount> {
        (amount >= Decimal::ZERO).then_some(Self { amount, currency, per, monthly: None }).ok_or(InvalidAmount { amount })
    }

    pub fn capped(self, monthly: Decimal) -> Result<Self, InvalidAmount> {
        let Self { amount: cap, .. } = Self::new(monthly, self.currency, Period::Month)?;
        Ok(if cap < self.over(Period::Month) { Self { monthly: Some(cap), ..self } } else { self })
    }

    pub const fn free(currency: Currency) -> Self { Self { amount: Decimal::ZERO, currency, per: Period::Hour, monthly: None } }

    pub const fn currency(self) -> Currency { self.currency }

    pub const fn is_capped(self) -> bool { self.monthly.is_some() }

    pub const fn per(self) -> Period { self.per }

    pub fn over(self, period: Period) -> Decimal {
        match (self.monthly, period) {
            (Some(monthly), Period::Month | Period::Year) => spread(monthly, Period::Month, period),
            (Some(_) | None, _) => spread(self.amount, self.per, period),
        }
    }

    pub fn hourly(self) -> Decimal { self.over(Period::Hour).round_dp(Self::DIGITS).normalize() }

    pub fn sum(rates: impl IntoIterator<Item = Result<Self, Unrated>>) -> Result<Self, Unrated> {
        rates.into_iter().reduce(|total, rate| total?.plus(rate?)).unwrap_or_else(|| Err(Unrated::Unknown(Vec::new())))
    }

    pub fn plus(self, other: Self) -> Result<Self, Unrated> {
        match [self, other] {
            [rate, free] | [free, rate] if free.amount.is_zero() => Ok(rate),
            _ if self.currency == other.currency => Ok(self.joined(other)),
            _ => Err(Unrated::Currencies(self.currency, other.currency)),
        }
    }

    pub fn by_currency(rates: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let totals = rates.into_iter().into_grouping_map_by(|rate| rate.currency).reduce(|total, _, rate| total.joined(rate));
        totals.into_values().sorted_by_key(|total| total.currency).collect()
    }

    fn joined(self, other: Self) -> Self {
        let per = if self.per == other.per { self.per } else { Period::Hour };
        let monthly = (self.is_capped() || other.is_capped()).then(|| self.over(Period::Month).saturating_add(other.over(Period::Month)));
        Self { amount: spread(self.amount, self.per, per).saturating_add(spread(other.amount, other.per, per)), per, monthly, ..self }
    }

    pub fn times(self, count: Decimal) -> Self { self.each(|amount| amount.saturating_mul(count.max(Decimal::ZERO))) }

    pub fn split(self, parts: NonZero<u32>) -> Self { self.each(|amount| amount / Decimal::from(parts.get())) }

    pub fn rounded(self) -> Self { self.each(|amount| amount.round_dp(Self::DIGITS).normalize()) }

    fn each(self, change: impl Fn(Decimal) -> Decimal) -> Self { Self { amount: change(self.amount), monthly: self.monthly.map(&change), ..self } }

    pub fn count_within(self, limit: Self) -> Option<u64> {
        let [each, limited] = [self, limit].map(|rate| rate.over(limit.per));
        let count = || limited.checked_div(each).and_then(|count| count.round_dp(Self::DIGITS).to_u64()).unwrap_or(u64::MAX);
        (self.currency == limit.currency).then(count)
    }
}

impl PartialEq for Rate {
    fn eq(&self, other: &Self) -> bool { self.partial_cmp(other) == Some(Ordering::Equal) }
}

impl Eq for Rate {}

impl PartialOrd for Rate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        const EXACT: u32 = 15;
        match [Period::Hour, Period::Month].map(|period| self.over(period).round_dp(EXACT).cmp(&other.over(period).round_dp(EXACT))) {
            _ if self.currency != other.currency => None,
            [running, monthly] if running == monthly => Some(running),
            [Ordering::Equal, order] | [order, Ordering::Equal] => Some(order),
            [Ordering::Less | Ordering::Greater, _] => None,
        }
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { amount, currency, per, monthly } = self.rounded();
        write!(out, "{amount} {currency} per {per}")?;
        monthly.iter().try_for_each(|cap| write!(out, ", {cap} {currency} for a whole month"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    amount: Decimal,
    currency: Currency,
    per: Period,
    monthly: Option<Decimal>,
}

impl TryFrom<Stated> for Rate {
    type Error = InvalidAmount;

    fn try_from(Stated { amount, currency, per, monthly }: Stated) -> Result<Self, InvalidAmount> {
        let rate = Self::new(amount, currency, per)?;
        monthly.map_or(Ok(rate), |cap| rate.capped(cap))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{amount} is no price, as it is below zero")]
pub struct InvalidAmount {
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unrated {
    #[error("no price is known{}", fmt::from_fn(|out| if _0.is_empty() { Ok(()) } else { write!(out, ". {}", _0.iter().format(". ")) }))]
    Unknown(Vec<Gap>),
    #[error(transparent)]
    Invalid(#[from] InvalidAmount),
    #[error("it is charged by a size nobody stated, or by what is read, written or sent")]
    Metered,
    #[error("it is paid ahead for one of {_0} terms, and the order names none")]
    Terms(usize),
    #[error("its parts are charged in {_0} and in {_1}")]
    Currencies(Currency, Currency),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn spread(amount: Decimal, from: Period, to: Period) -> Decimal { amount.saturating_mul(to.seconds().into()) / Decimal::from(from.seconds()) }
