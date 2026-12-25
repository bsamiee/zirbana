use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws-prices", feature = "azure", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Provider;
use zirbana_accounts::ProviderError;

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
    pub currency: String,
    pub amount: Decimal,
    pub charge: Charge = Charge::Usage,
    pub measure: Measure = Measure::Item,
    pub period: Period,
    pub count: u32 = 1,
    pub first_amount: Option<Decimal> = None,
}

impl Price {
    #[must_use]
    pub fn unit_rate(&self) -> Option<Decimal> {
        let seconds = match (self.charge, self.period) {
            (Charge::Usage, Period::Second) => 1,
            (Charge::Usage, Period::Hour) => 3_600,
            (Charge::Usage, Period::Day) => 24 * 3_600,
            (Charge::Usage, Period::Week) => 7 * 24 * 3_600,
            _ => return None,
        };
        self.amount.checked_div(Decimal::from(self.count) * Decimal::from(seconds))
    }

    #[must_use]
    pub fn of_bytes(self, bytes: NonZero<u64>) -> Option<Self> {
        let count = if self.measure == Measure::Item { 1 } else { bytes.get().div_ceil(self.measure.size()) };
        let total = |amount: Decimal| amount.checked_mul(count.into());
        Some(Self { amount: total(self.amount)?, measure: Measure::Item, first_amount: self.first_amount.and_then(total), ..self })
    }

    #[cfg(any(feature = "aws-prices", feature = "azure", feature = "digitalocean", feature = "google"))]
    fn read(provider: Provider, product: String, (amount, currency): (Decimal, String), unit: &str, limits: &str) -> Result<Self, ProviderError> {
        let words = unit.to_ascii_lowercase();
        let words = words.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| !matches!(*word, "" | "1" | "item" | "per")).collect::<Vec<_>>();
        let (period, measure) = words.split_last().unwrap_or((&"", &[]));
        let measure = match (measure, provider) {
            ([], _) => Some(Measure::Item),
            (["gib" | "giby"], _) | (["gb"], Provider::Aws) => Some(Measure::Gibibyte),
            (["gby"], _) | (["gb"], Provider::Digitalocean) => Some(Measure::Gigabyte),
            _ => None,
        };
        let period = match *period {
            "s" | "second" | "seconds" => Some(Period::Second),
            "h" | "hr" | "hrs" | "hour" | "hours" => Some(Period::Hour),
            "d" | "day" | "days" => Some(Period::Day),
            "mo" | "month" | "months" => Some(Period::Month),
            _ => None,
        };
        let unread =
            || ProviderError::sdk(provider, "read a price")(format!("{product} costs {amount} {currency} per {unit}{limits}. The total depends on how much you use, so add an estimate of your own"));
        let (measure, period) = measure.zip(period).filter(|_| limits.is_empty()).ok_or_else(unread)?;
        Ok(Self { product, currency, amount, measure, period, .. })
    }
}

impl fmt::Display for Price {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { product, currency, amount, charge, measure, period, count, first_amount } = self;
        write!(formatter, "{product} {amount} {currency} {charge}{measure}")?;
        match (period, count) {
            (Period::Once, _) => write!(formatter, " {period}"),
            (_, 1) => write!(formatter, " per {period}"),
            _ => write!(formatter, " per {count} {period}s"),
        }?;
        first_amount.iter().try_for_each(|first_amount| write!(formatter, " ({first_amount} {currency} for the first term)"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    #[display("")]
    Item,
    #[display(" per GiB")]
    Gibibyte,
    #[display(" per GB")]
    Gigabyte,
}

impl Measure {
    #[must_use]
    pub const fn size(self) -> u64 {
        match self {
            Self::Item => 1,
            Self::Gibibyte => 1 << 30,
            Self::Gigabyte => 1_000_000_000,
        }
    }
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
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Charge {
    #[display("usage rate")]
    Usage,
    Cap,
    Prepaid,
}

#[derive(Debug, Default)]
pub struct Product {
    pub attributes: BTreeMap<String, String>,
    pub rates: Vec<Result<Price, ProviderError>>,
}

impl Product {
    #[must_use]
    pub fn has(&self, attribute: &str, value: &str) -> bool { self.attributes.get(attribute).is_some_and(|held| held.eq_ignore_ascii_case(value)) }
}

#[derive(Debug, Default)]
pub struct Listing {
    pub products: Vec<Product>,
    pub failure: Option<ProviderError>,
}

impl Listing {
    pub fn quote(&self, subject: &str, sells: impl Fn(&Product) -> bool) -> (Vec<Price>, Vec<String>) {
        let rates = self.products.iter().filter(|product| sells(product)).flat_map(|product| &product.rates);
        let (prices, unread): (Vec<_>, Vec<_>) = rates.map(|rate| rate.as_ref().cloned()).partition_result();
        let warnings = self.failure.iter().chain(unread).map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
        let missing = (prices.is_empty() && warnings.is_empty()).then(|| format!("The catalog names no price for {subject}"));
        (prices, warnings.into_iter().chain(missing).collect())
    }

    pub fn prices(self) -> Result<Vec<Price>, ProviderError> { self.failure.map(Err).into_iter().chain(self.products.into_iter().flat_map(|product| product.rates)).collect() }
}
