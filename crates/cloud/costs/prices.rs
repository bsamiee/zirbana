use core::{fmt, iter, iter::Sum, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::rates::{Currency, Period, Rate, Unrated};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-prices")]
mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "accounts")]
mod lists;

#[cfg(feature = "accounts")]
pub use lists::{PriceList, Query};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PRICES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{product} {}", charge.display(*currency))]
pub struct Price {
    pub product: String,
    pub currency: Currency,
    #[serde(flatten)]
    pub charge: Charge,
}

impl Price {
    pub fn listed(product: String, gigabyte: Measure, tiers: impl IntoIterator<Item = Tier>) -> Result<Self, UnreadablePrice> {
        let tiers = tiers.into_iter().sorted_by_key(|tier| tier.from).collect_vec();
        match charge(&tiers, gigabyte) {
            Some((currency, charge)) => Ok(Self { product, currency, charge }),
            None => Err(UnreadablePrice { product, tiers }),
        }
    }

    pub fn rate(&self) -> Result<Rate, Unrated> {
        match &self.charge {
            Charge::Usage(Usage { amount, measure: Measure::Item, period, monthly_cap }) => {
                let rate = Rate::new(*amount, self.currency, *period)?;
                Ok(monthly_cap.map_or(Ok(rate), |cap| rate.capped(cap))?)
            }
            Charge::Usage(Usage { measure: Measure::Gibibyte | Measure::Gigabyte, .. }) => Err(Unrated::Unsized),
            Charge::Prepaid { terms } => match terms.as_slice() {
                [Term { amount, count, period, .. }] => Ok(Rate::new(*amount, self.currency, *period)?.split(*count)),
                terms => Err(Unrated::Terms(terms.len())),
            },
            Charge::Metered(_) => Err(Unrated::Metered),
        }
    }

    #[must_use]
    pub fn unit(&self) -> String {
        match &self.charge {
            Charge::Usage(Usage { measure, period, .. }) => measure.unit().map_or_else(|| period.to_string(), |unit| format!("{unit} per {period}")),
            Charge::Metered(Metered { measure, tiers, .. }) => {
                let unit = measure.unit().unwrap_or("piece");
                iter::chain([unit.to_owned()], tiers.iter().map(|TierRate { from, amount }| format!("{} {} above {}", amount.normalize(), self.currency, from.normalize()))).join(", ")
            }
            Charge::Prepaid { terms } => terms.iter().map(Term::length).join(" or "),
        }
    }

    #[must_use]
    pub const fn is_metered(&self) -> bool { matches!(self.charge, Charge::Metered(_) | Charge::Usage(Usage { measure: Measure::Gibibyte | Measure::Gigabyte, .. })) }

    #[must_use]
    pub fn times(self, count: Decimal) -> Self {
        let scaled = |amount: Decimal| amount.saturating_mul(count);
        let charge = match self.charge {
            Charge::Usage(usage) => Charge::Usage(Usage { amount: scaled(usage.amount), monthly_cap: usage.monthly_cap.map(scaled), ..usage }),
            Charge::Prepaid { terms } => Charge::Prepaid { terms: terms.into_iter().map(|term| Term { amount: scaled(term.amount), first_amount: term.first_amount.map(scaled), ..term }).collect() },
            metered @ Charge::Metered(_) => metered,
        };
        Self { charge, ..self }
    }

    #[must_use]
    pub fn of_bytes(self, bytes: NonZero<u64>) -> Self {
        match self.charge {
            Charge::Usage(Usage { measure: Measure::Gibibyte | Measure::Gigabyte, .. }) => self.sized(|size| bytes.get().div_ceil(size).into()),
            Charge::Usage(_) | Charge::Prepaid { .. } | Charge::Metered(_) => self,
        }
    }

    fn sized(self, count: impl FnOnce(u64) -> Decimal) -> Self {
        match self.charge {
            Charge::Usage(usage) => Self { charge: Charge::Usage(Usage { measure: Measure::Item, ..usage }), ..self }.times(count(usage.measure.size())),
            Charge::Prepaid { .. } | Charge::Metered(_) => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(tag = "charge", rename_all = "lowercase")]
pub enum Charge {
    Usage(Usage),
    Prepaid { terms: Vec<Term> },
    Metered(Metered),
}

impl Charge {
    fn display(&self, currency: Currency) -> impl fmt::Display {
        fmt::from_fn(move |out| match self {
            Self::Usage(Usage { amount, measure, period, monthly_cap }) => {
                write!(out, "{} {currency}{measure} per {period}", amount.normalize())?;
                monthly_cap.iter().try_for_each(|cap| write!(out, ", at most {} {currency} per month", cap.normalize()))
            }
            Self::Prepaid { terms } => write!(out, "{} paid ahead", terms.iter().format_with(" or ", |term, write| write(&term.display(currency)))),
            Self::Metered(Metered { amount, measure, tiers }) => {
                write!(out, "{} {currency}{measure}", amount.normalize())?;
                tiers.iter().try_for_each(|TierRate { from, amount }| write!(out, ", {} {currency}{measure} above {}", amount.normalize(), from.normalize()))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub measure: Measure = Measure::Item,
    pub period: Period,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", description = "Most that a calendar month costs, however long it is used.")]
    pub monthly_cap: Option<Decimal> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(description = "Charged for what is read, written or sent, whenever that happens.")]
pub struct Metered {
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub measure: Measure,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "Other amounts for what goes beyond a quantity.")]
    pub tiers: Vec<TierRate> = Vec::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct TierRate {
    #[schemars(with = "String", description = "Quantity from which the amount counts, in the measure of the charge.")]
    pub from: Decimal,
    #[schemars(with = "String")]
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Term {
    #[schemars(description = "Name of the term in an order.")]
    pub id: String,
    #[schemars(with = "String", description = "Amount of each renewal.")]
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", description = "Amount of the first term, when it differs.")]
    pub first_amount: Option<Decimal> = None,
    pub count: NonZero<u32>,
    pub period: Period,
}

impl Term {
    fn display(&self, currency: Currency) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            write!(out, "{} {currency} per {}", self.amount.normalize(), self.length())?;
            self.first_amount.iter().try_for_each(|first| write!(out, " ({} {currency} for the first)", first.normalize()))
        })
    }

    #[must_use]
    pub fn length(&self) -> impl fmt::Display {
        fmt::from_fn(|out| match self.count.get() {
            1 => write!(out, "{}", self.period),
            count => write!(out, "{count} {}s", self.period),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    Item,
    Gibibyte,
    Gigabyte,
}

impl fmt::Display for Measure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.unit().iter().try_for_each(|unit| write!(out, " per {unit}")) }
}

impl Measure {
    #[must_use]
    pub const fn unit(self) -> Option<&'static str> {
        match self {
            Self::Item => None,
            Self::Gibibyte => Some("GiB"),
            Self::Gigabyte => Some("GB"),
        }
    }

    #[must_use]
    pub const fn size(self) -> u64 {
        match self {
            Self::Item => 1,
            Self::Gibibyte => 1 << 30,
            Self::Gigabyte => 1_000_000_000,
        }
    }
}

// --- [ESTIMATES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Estimate {
    #[schemars(description = "Prices of the parts, which add up.")]
    pub prices: Vec<Price> = Vec::new(),
    #[serde(rename = "priceOmissions", skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "What the prices leave out, as no list states it.")]
    pub omissions: Vec<String> = Vec::new(),
    #[serde(rename = "priceFailures", skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "Lists that could not be read, each with its reason.")]
    pub failures: Vec<String> = Vec::new(),
}

impl Estimate {
    #[must_use]
    pub fn of<'list>(subject: &str, products: impl IntoIterator<Item = &'list Product>) -> Self {
        let (prices, unreadable): (Vec<_>, Vec<_>) = products.into_iter().map(|product| product.price.clone()).partition_result();
        let unmatched = match prices.len() + unreadable.len() {
            0 => Some(format!("The price list names no price for {subject}")),
            1 => None,
            count => Some(format!("The price list names {count} products for {subject}, and not which of them it is")),
        };
        Self { prices, omissions: unreadable.iter().map(ToString::to_string).chain(unmatched).collect(), .. }
    }

    #[must_use]
    pub fn free(subject: &str) -> Self { Price { product: subject.to_owned(), currency: Currency::USD, charge: Charge::Usage(Usage { amount: Decimal::ZERO, period: Period::Hour, .. }) }.into() }

    #[must_use]
    pub fn times(self, count: Decimal) -> Self { self.each(|price| price.times(count)) }

    #[must_use]
    pub fn of_bytes(self, bytes: NonZero<u64>) -> Self { self.each(|price| price.of_bytes(bytes)) }

    fn each(self, change: impl Fn(Price) -> Price) -> Self { Self { prices: self.prices.into_iter().map(change).collect(), ..self } }

    #[must_use]
    pub fn omit(self, parts: impl IntoIterator<Item = String>) -> Self { Self { omissions: self.omissions.into_iter().chain(parts).collect(), ..self } }

    #[must_use]
    pub const fn is_complete(&self) -> bool { !self.prices.is_empty() && self.omissions.is_empty() && self.failures.is_empty() }

    pub fn rate(&self) -> Result<Rate, Unrated> {
        match self.gaps().cloned().collect::<Vec<_>>() {
            gaps if gaps.is_empty() => Rate::sum(self.prices.iter().map(Price::rate)),
            gaps => Err(Unrated::Unknown(gaps)),
        }
    }

    pub fn fixed(&self) -> Result<Option<Rate>, Unrated> {
        let rates = self.prices.iter().filter(|price| !price.is_metered()).map(Price::rate);
        rates.reduce(|total, rate| total?.plus(rate?)).transpose()
    }

    pub fn metered(&self) -> impl Iterator<Item = &Price> { self.prices.iter().filter(|price| price.is_metered()) }

    fn gaps(&self) -> impl Iterator<Item = &String> { self.omissions.iter().chain(&self.failures) }
}

impl From<Price> for Estimate {
    fn from(price: Price) -> Self { Self { prices: vec![price], .. } }
}

impl Sum for Estimate {
    fn sum<I: Iterator<Item = Self>>(parts: I) -> Self {
        let (prices, omissions, failures): (Vec<_>, Vec<_>, Vec<_>) = parts.map(|part| (part.prices, part.omissions, part.failures)).multiunzip();
        Self { prices: prices.concat(), omissions: omissions.concat(), failures: failures.concat() }
    }
}

impl fmt::Display for Estimate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.prices.as_slice() {
            [] => formatter.write_str("no known price"),
            prices => write!(formatter, "{}", prices.iter().format(", ")),
        }?;
        let mut gaps = self.gaps().peekable();
        if gaps.peek().is_some() { write!(formatter, " ({})", gaps.format("; ")) } else { Ok(()) }
    }
}

// --- [PRODUCTS]

#[derive(Debug, Clone)]
pub struct Product {
    pub attributes: BTreeMap<String, String>,
    pub regions: Option<BTreeSet<String>>,
    pub price: Result<Price, UnreadablePrice>,
}

impl Product {
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&str> { self.attributes.get(name).map(String::as_str) }

    #[must_use]
    pub fn has(&self, attribute: &str, value: &str) -> bool { self.attribute(attribute).is_some_and(|actual| actual.eq_ignore_ascii_case(value)) }

    #[must_use]
    pub fn is_sold_in(&self, region: &str) -> bool { self.regions.as_ref().is_none_or(|regions| regions.contains(region)) }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{amount} {currency} per {unit} from {from}")]
pub struct Tier {
    pub from: Decimal,
    pub amount: Decimal,
    pub currency: String,
    pub unit: String,
    pub monthly_cap: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{product} {}", fmt::from_fn(|out| match tiers.as_slice() {
    [] => out.write_str("has no rate in the price list that can be read"),
    tiers => write!(out, "costs {}. The total depends on how much you use, so add an estimate of your own", tiers.iter().format(", ")),
}))]
pub struct UnreadablePrice {
    pub product: String,
    pub tiers: Vec<Tier>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn charge(tiers: &[Tier], gigabyte: Measure) -> Option<(Currency, Charge)> {
    let Tier { amount, currency, unit, monthly_cap, .. } = tiers.last()?;
    let charged = tiers.iter().skip_while(|tier| tier.amount.is_zero());
    let is_consistent = tiers.is_sorted_by(|tier, next| tier.from < next.from) && charged.clone().all(|tier| (&tier.currency, &tier.unit) == (currency, unit));
    let (measure, period) = per(unit, gigabyte).filter(|_| is_consistent)?;
    let mut rates = charged.map(|tier| TierRate { from: tier.from, amount: tier.amount }).dedup_by(|rate, next| rate.amount == next.amount);
    let first = rates.next().map_or(Decimal::ZERO, |rate| rate.amount);
    let further = rates.collect_vec();
    let charge = match period {
        Some(period) => further.is_empty().then_some(Charge::Usage(Usage { amount: *amount, measure, period, monthly_cap: *monthly_cap }))?,
        None => Charge::Metered(Metered { amount: first, measure, tiers: further }),
    };
    Some((currency.parse().ok()?, charge))
}

fn per(unit: &str, gigabyte: Measure) -> Option<(Measure, Option<Period>)> {
    let normalized = unit.to_ascii_lowercase();
    let words = normalized.rsplit(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| !matches!(*word, "" | "1" | "item" | "per")).collect_vec();
    let (period, measured) = match words.as_slice() {
        ["s" | "second" | "seconds", measured @ ..] => (Some(Period::Second), measured),
        ["h" | "hr" | "hrs" | "hour" | "hours", measured @ ..] => (Some(Period::Hour), measured),
        ["d" | "day" | "days", measured @ ..] => (Some(Period::Day), measured),
        ["mo" | "month" | "months", measured @ ..] => (Some(Period::Month), measured),
        measured => (None, measured),
    };
    let measure = match measured {
        [] | ["iops" | "gibps" | "mibps"] if period.is_some() => Measure::Item,
        ["gib" | "giby"] => Measure::Gibibyte,
        ["gby"] => Measure::Gigabyte,
        ["gb"] => gigabyte,
        _ => return None,
    };
    Some((measure, period))
}
