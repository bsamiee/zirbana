use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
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
    pub scope: PriceScope = PriceScope::Public,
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
            Measure::Gigabyte => formatter.write_str(" per GB"),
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
    Gigabyte,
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

#[derive(Debug, Default)]
pub struct Product {
    pub attributes: BTreeMap<String, String>,
    pub prices: Vec<Price>,
    pub unread: Vec<ProviderError>,
}

impl Product {
    #[must_use]
    pub fn new(attributes: BTreeMap<String, String>, rates: impl IntoIterator<Item = Result<Price, ProviderError>>) -> Self {
        let (prices, unread) = rates.into_iter().partition_result();
        Self { attributes, prices, unread }
    }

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
        let sold = self.products.iter().filter(|product| sells(product)).collect::<Vec<_>>();
        let prices = sold.iter().flat_map(|product| product.prices.iter().cloned()).collect::<Vec<_>>();
        let unread = self.failure.iter().chain(sold.iter().flat_map(|product| &product.unread)).map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
        let missing = (prices.is_empty() && unread.is_empty()).then(|| format!("The catalog names no price for {subject}"));
        (prices, unread.into_iter().chain(missing).collect())
    }

    pub fn prices(self) -> Result<Vec<Price>, ProviderError> {
        let rates = self.products.into_iter().flat_map(|product| product.unread.into_iter().map(Err).chain(product.prices.into_iter().map(Ok)));
        self.failure.into_iter().map(Err).chain(rates).collect()
    }
}

impl From<ProviderError> for Listing {
    fn from(failure: ProviderError) -> Self { Self { products: Vec::new(), failure: Some(failure) } }
}

impl From<(Vec<Product>, Option<ProviderError>)> for Listing {
    fn from((products, failure): (Vec<Product>, Option<ProviderError>)) -> Self { Self { products, failure } }
}
