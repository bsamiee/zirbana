use core::str::FromStr;

use itertools::Itertools;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, serde::float};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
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
    const fn seconds(self) -> u64 {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "What something costs over time.")]
pub struct Rate {
    #[serde(serialize_with = "float::serialize", deserialize_with = "unsigned")]
    #[schemars(with = "f64", extend("minimum" = 0), description = "Amount in `currency`.")]
    pub amount: Decimal,
    #[schemars(description = "Currency in which the supplier states its prices, such as `USD`.")]
    pub currency: Currency,
    pub per: Period,
}

impl Rate {
    fn over(self, period: Period) -> Decimal { self.amount.saturating_mul(period.seconds().into()) / Decimal::from(self.per.seconds()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{} {currency} per hour, {} {currency} per month", hourly.round_dp(9).normalize(), monthly.round_dp(9).normalize())]
#[schemars(description = "What something costs. A month has 730 hours, and costs less than they add up to where its supplier caps it.")]
pub struct Cost {
    pub currency: Currency,
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64")]
    pub hourly: Decimal,
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64")]
    pub monthly: Decimal,
}

impl Cost {
    pub fn capped(self, monthly: Decimal) -> Self { Self { monthly: self.monthly.min(monthly), ..self } }
    pub fn times(self, count: Decimal) -> Self { Self::new(self.currency, [self.hourly, self.monthly].map(|amount| amount.saturating_mul(count))) }

    pub fn over(self, period: Period) -> Decimal {
        let (amount, per) = if period < Period::Month { (self.hourly, Period::Hour) } else { (self.monthly, Period::Month) };
        Rate { amount, currency: self.currency, per }.over(period)
    }

    pub fn count_within(self, limit: Rate) -> Option<u64> {
        let count = || limit.amount.checked_div(self.over(limit.per)).map_or(u64::MAX, |count| count.round_dp(9).max(Decimal::ZERO).to_u64().unwrap_or(u64::MAX));
        (self.currency == limit.currency).then(count)
    }

    pub fn totals(costs: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let plus = |total: Self, _: &Currency, cost: Self| Self::new(total.currency, [total.hourly.saturating_add(cost.hourly), total.monthly.saturating_add(cost.monthly)]);
        let totals = costs.into_iter().into_grouping_map_by(|cost| cost.currency).reduce(plus).into_values().sorted_by_key(|total| total.currency);
        let (free, due): (Vec<_>, Vec<_>) = totals.partition(|total| total.hourly.is_zero() && total.monthly.is_zero());
        if due.is_empty() { free.into_iter().take(1).collect() } else { due }
    }

    fn new(currency: Currency, amounts: [Decimal; 2]) -> Self {
        let [hourly, monthly] = amounts.map(|amount| amount.round_sf(15).unwrap_or(amount));
        Self { currency, hourly, monthly }
    }
}

impl From<Rate> for Cost {
    fn from(rate: Rate) -> Self { Self::new(rate.currency, [Period::Hour, Period::Month].map(|period| rate.over(period))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsigned<'wire, D: Deserializer<'wire>>(deserializer: D) -> Result<Decimal, D::Error> {
    let amount = <Decimal as Deserialize>::deserialize(deserializer)?;
    (amount >= Decimal::ZERO).then_some(amount).ok_or_else(|| D::Error::custom(format_args!("{amount} is below zero")))
}
