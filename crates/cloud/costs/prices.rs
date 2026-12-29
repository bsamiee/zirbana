use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-prices")]
mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PRICES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub product: String,
    pub currency: String,
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub charge: Charge = Charge::Usage,
    pub measure: Measure = Measure::Item,
    pub period: Period,
    pub count: u32 = 1,
    #[schemars(with = "Option<String>")]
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
        let first_amount = match self.first_amount {
            Some(amount) => Some(total(amount)?),
            None => None,
        };
        Some(Self { amount: total(self.amount)?, measure: Measure::Item, first_amount, ..self })
    }

    pub fn from_rate(provider: Provider, gigabyte: Measure, product: String, (amount, currency): (Decimal, String), unit: &str, limits: &str) -> Result<Self, ProviderError> {
        let normalized = unit.to_ascii_lowercase();
        let mut parts = normalized.rsplit(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| !matches!(*word, "" | "1" | "item" | "per"));
        let period = match parts.next() {
            Some("s" | "second" | "seconds") => Some(Period::Second),
            Some("h" | "hr" | "hrs" | "hour" | "hours") => Some(Period::Hour),
            Some("d" | "day" | "days") => Some(Period::Day),
            Some("mo" | "month" | "months") => Some(Period::Month),
            _ => None,
        };
        let measure = match (parts.next(), parts.next()) {
            (None, None) => Some(Measure::Item),
            (Some("gib" | "giby"), None) => Some(Measure::Gibibyte),
            (Some("gby"), None) => Some(Measure::Gigabyte),
            (Some("gb"), None) => Some(gigabyte),
            _ => None,
        };
        let unsupported =
            || ProviderError::sdk(provider, "read a price")(format!("{product} costs {amount} {currency} per {unit}{limits}. The total depends on how much you use, so add an estimate of your own"));
        let (measure, period) = measure.zip(period).filter(|_| limits.is_empty()).ok_or_else(unsupported)?;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Charge {
    #[display("usage rate")]
    Usage,
    Cap,
    Prepaid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Estimate {
    pub prices: Vec<Price>,
    #[serde(rename = "priceWarnings", skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Estimate {
    #[must_use]
    pub fn new(subject: &str, list: &Result<Arc<[Product]>, ProviderError>, sells: impl Fn(&Product) -> bool) -> Self {
        list.as_ref().map_or_else(Self::unknown, |products| Self::of(subject, products.iter().filter(|product| sells(product))))
    }

    #[must_use]
    pub fn of<'list>(subject: &str, products: impl IntoIterator<Item = &'list Product>) -> Self {
        let rates = products.into_iter().flat_map(|product| &product.rates).map(|rate| rate.as_ref().cloned());
        let (prices, unreadable): (Vec<_>, Vec<_>) = rates.partition_result();
        let missing = (prices.is_empty() && unreadable.is_empty()).then(|| format!("The price list names no price for {subject}"));
        Self { prices, warnings: unreadable.into_iter().map(|rate| Report::new(rate).to_string()).chain(missing).collect() }
    }

    #[must_use]
    pub fn unknown(reason: &ProviderError) -> Self { Self::default().warn([Report::new(reason).to_string()]) }

    #[must_use]
    pub fn of_bytes(self, bytes: NonZero<u64>) -> Self { Self { prices: self.prices.into_iter().filter_map(|price| price.of_bytes(bytes)).collect(), ..self } }

    #[must_use]
    pub fn warn(self, reasons: impl IntoIterator<Item = String>) -> Self { Self { warnings: self.warnings.into_iter().chain(reasons).collect(), ..self } }

    #[must_use]
    pub const fn is_complete(&self) -> bool { !self.prices.is_empty() && self.warnings.is_empty() }

    #[must_use]
    pub fn total(&self) -> Option<&Price> {
        let charged = self.prices.iter().filter(|price| price.charge != Charge::Cap).exactly_one().ok();
        charged.filter(|price| self.is_complete() && price.measure == Measure::Item)
    }
}

impl fmt::Display for Estimate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.prices.as_slice() {
            [] => formatter.write_str("no known price"),
            prices => write!(formatter, "{}", prices.iter().format(", ")),
        }?;
        match self.warnings.as_slice() {
            [] => Ok(()),
            warnings => write!(formatter, " ({})", warnings.iter().format("; ")),
        }
    }
}

// --- [PRICE_LISTS]

#[async_trait]
pub trait PriceList: fmt::Debug + Send + Sync {
    async fn products(&self, query: Query<'_>, at: Timestamp) -> Result<Arc<[Product]>, ProviderError>;
}

#[derive(Debug, Clone, Copy)]
pub struct Query<'query> {
    pub service: &'query str,
    pub region: Option<&'query str> = None,
    pub terms: &'query [(&'query str, &'query str)] = &[],
}

impl Query<'_> {
    #[must_use]
    pub fn selects(&self, product: &Product) -> bool { self.region.is_none_or(|region| product.is_sold_in(region)) && self.terms.iter().all(|(attribute, value)| product.has(attribute, value)) }
}

#[derive(Debug, Default)]
pub struct Product {
    pub attributes: BTreeMap<String, String>,
    pub regions: Option<BTreeSet<String>>,
    pub rates: Vec<Result<Price, ProviderError>>,
}

impl Product {
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&str> { self.attributes.get(name).map(String::as_str) }

    #[must_use]
    pub fn has(&self, attribute: &str, value: &str) -> bool { self.attribute(attribute).is_some_and(|actual| actual.eq_ignore_ascii_case(value)) }

    #[must_use]
    pub fn is_sold_in(&self, region: &str) -> bool { self.regions.as_ref().is_none_or(|regions| regions.contains(region)) }
}
