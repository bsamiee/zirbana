use core::fmt;
use core::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-prices")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub product: String,
    pub scope: PriceScope,
    pub currency: String,
    pub amount: Decimal,
    pub charge: Charge,
    pub measure: Measure,
    pub period: Period,
    pub count: u32,
    pub first_amount: Option<Decimal>,
}

impl Price {
    #[must_use]
    pub const fn public(product: String, currency: String, amount: Decimal, charge: Charge, period: Period) -> Self {
        Self { product, scope: PriceScope::Public, currency, amount, charge, measure: Measure::Item, period, count: 1, first_amount: None }
    }

    #[must_use]
    pub fn unit_rate(&self) -> Option<Decimal> {
        let seconds = match (self.charge, self.period) {
            (Charge::Usage, Period::Second) => Duration::from_secs(1),
            (Charge::Usage, Period::Hour) => Duration::from_hours(1),
            (Charge::Usage, Period::Day) => Duration::from_hours(24),
            (Charge::Usage, Period::Week) => Duration::from_hours(7 * 24),
            _ => return None,
        };
        self.amount.checked_div(Decimal::from(self.count) * Decimal::from(seconds.as_secs()))
    }
}

impl fmt::Display for Price {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { product, scope, currency, amount, charge, measure, period, count, first_amount } = self;
        write!(formatter, "{product} {scope} {amount} {currency} {charge}")?;
        match measure {
            Measure::Item => Ok(()),
            Measure::Gibibyte => formatter.write_str(" per GiB"),
        }?;
        match (period, count) {
            (Period::Once, _) => write!(formatter, " {period}"),
            (_, 1) => write!(formatter, " per {period}"),
            _ => write!(formatter, " per {count} {period}s"),
        }?;
        first_amount.iter().try_for_each(|first_amount| write!(formatter, " ({first_amount} {currency} for the first term)"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    Item,
    Gibibyte,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Period {
    Second,
    Hour,
    Day,
    Week,
    Month,
    Year,
    #[serde(rename = "none")]
    #[display("one-time")]
    Once,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Charge {
    #[display("usage rate")]
    Usage,
    #[display("cap")]
    Cap,
    #[display("prepaid")]
    Prepaid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
pub enum PriceScope {
    #[serde(rename = "public-catalog")]
    #[display("public catalog")]
    Public,
    #[serde(rename = "account-catalog")]
    #[display("account catalog")]
    Account,
}
