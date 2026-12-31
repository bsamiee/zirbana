use core::{fmt, iter, iter::Sum, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rust_decimal::{Decimal, serde::float, serde::float_option};
use serde::{Deserialize, Serialize};

use crate::{
    Gap,
    rates::{Currency, Period, Rate, Unrated},
};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{product} {charge}")]
pub struct Price {
    pub product: String,
    #[serde(flatten)]
    pub charge: Charge,
}

impl Price {
    pub fn listed(product: String, gigabyte: Measure, tiers: impl IntoIterator<Item = Tier>) -> Result<Self, UnreadablePrice> {
        let tiers = tiers.into_iter().sorted_by_key(|tier| tier.from).collect_vec();
        match charge(&tiers, gigabyte) {
            Some(charge) => Ok(Self { product, charge }),
            None => Err(UnreadablePrice { product, tiers }),
        }
    }

    pub const fn currency(&self) -> Currency {
        match self.charge {
            Charge::Usage { rate, .. } => rate.currency(),
            Charge::Prepaid { currency, .. } | Charge::Metered { currency, .. } => currency,
        }
    }

    pub fn rate(&self) -> Result<Rate, Unrated> {
        match &self.charge {
            Charge::Usage { rate, measure: None } => Ok(*rate),
            Charge::Usage { measure: Some(_), .. } | Charge::Metered { .. } => Err(Unrated::Metered),
            Charge::Prepaid { currency, terms } => match terms.as_slice() {
                [Term { amount, count, period, .. }] => Ok(Rate::new(*amount, *currency, *period)?.split(*count)),
                terms => Err(Unrated::Terms(terms.len())),
            },
        }
    }

    pub fn unit_price(&self) -> Option<(Decimal, String)> {
        let cap = |rate: &Rate| if rate.is_capped() { format!(" with a cap of {} {} a month each", rate.rounded().over(Period::Month).normalize(), rate.currency()) } else { String::new() };
        match &self.charge {
            Charge::Usage { rate, measure: None } => Some((rate.hourly(), format!("{}{}", Period::Hour, cap(rate)))),
            Charge::Usage { rate, measure: Some(measure) } => Some((rate.over(rate.per()).normalize(), format!("{measure} per {}{}", rate.per(), cap(rate)))),
            Charge::Prepaid { terms, .. } => terms.iter().exactly_one().ok().map(|term| (term.amount.normalize(), term.length().to_string())),
            Charge::Metered { currency, amount, measure, tiers } => {
                let further = tiers.iter().map(|TierRate { from, amount }| format!(", {} {currency} above {}", amount.normalize(), from.normalize()));
                Some((amount.normalize(), iter::once(measure.to_string()).chain(further).collect()))
            }
        }
    }

    pub const fn is_metered(&self) -> bool { matches!(self.charge, Charge::Metered { .. } | Charge::Usage { measure: Some(_), .. }) }

    pub fn times(self, count: Decimal) -> Self {
        let scaled = |amount: Decimal| amount.saturating_mul(count);
        let charge = match self.charge {
            Charge::Usage { rate, measure } => Charge::Usage { rate: rate.times(count), measure },
            Charge::Prepaid { currency, terms } => {
                let terms = terms.into_iter().map(|term| Term { amount: scaled(term.amount), first_amount: term.first_amount.map(scaled), ..term });
                Charge::Prepaid { currency, terms: terms.collect() }
            }
            metered @ Charge::Metered { .. } => metered,
        };
        Self { charge, ..self }
    }

    pub fn of_bytes(self, bytes: NonZero<u64>) -> Self {
        match self.charge {
            Charge::Usage { rate, measure: Some(measure) } => Self { charge: rate.times(bytes.get().div_ceil(measure.bytes()).into()).into(), ..self },
            Charge::Usage { measure: None, .. } | Charge::Prepaid { .. } | Charge::Metered { .. } => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "charge", rename_all = "lowercase")]
pub enum Charge {
    Usage {
        #[serde(flatten)]
        rate: Rate,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(description = "Size that the rate pays for. Without one, it pays for one piece.")]
        measure: Option<Measure> = None,
    },
    Prepaid { currency: Currency, terms: Vec<Term> },
    #[schemars(description = "Charged for what is read, written or sent, whenever that happens.")]
    Metered {
        currency: Currency,
        #[serde(serialize_with = "float::serialize")]
        #[schemars(with = "f64")]
        amount: Decimal,
        measure: Measure,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[schemars(description = "Other amounts for what goes beyond a quantity.")]
        tiers: Vec<TierRate> = Vec::new(),
    },
}

impl From<Rate> for Charge {
    fn from(rate: Rate) -> Self { Self::Usage { rate, .. } }
}

impl fmt::Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage { rate, measure } => {
                write!(out, "{rate}")?;
                measure.iter().try_for_each(|measure| write!(out, " for each {measure}"))
            }
            Self::Prepaid { currency, terms } => write!(out, "{} paid ahead", terms.iter().format_with(" or ", |term, write| write(&term.display(*currency)))),
            Self::Metered { currency, amount, measure, tiers } => {
                write!(out, "{} {currency} per {measure}", amount.normalize())?;
                tiers.iter().try_for_each(|TierRate { from, amount }| write!(out, ", {} {currency} per {measure} above {}", amount.normalize(), from.normalize()))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TierRate {
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64", description = "Quantity from which the amount counts, in the measure of the charge.")]
    pub from: Decimal,
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64")]
    pub amount: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Term {
    #[schemars(description = "Name of the term in an order.")]
    pub id: String,
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64", description = "Amount of each renewal.")]
    pub amount: Decimal,
    #[serde(serialize_with = "float_option::serialize", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<f64>", description = "Amount of the first term, when it differs.")]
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

    pub fn length(&self) -> impl fmt::Display {
        fmt::from_fn(|out| match self.count.get() {
            1 => write!(out, "{}", self.period),
            count => write!(out, "{count} {}s", self.period),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    #[display("GiB")]
    Gibibyte,
    #[display("GB")]
    Gigabyte,
}

impl Measure {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Gibibyte => 1 << 30,
            Self::Gigabyte => 1_000_000_000,
        }
    }
}

// --- [ESTIMATES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Estimate {
    #[schemars(description = "Prices of the parts, which add up.")]
    pub prices: Vec<Price> = Vec::new(),
    #[serde(rename = "priceGaps", default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(description = "Parts without a price: those no list states, and those of a list that could not be read.")]
    pub gaps: Vec<Gap> = Vec::new(),
}

impl Estimate {
    pub fn of<'list>(subject: &str, products: impl IntoIterator<Item = &'list Product>) -> Self {
        let (prices, unreadable): (Vec<_>, Vec<_>) = products.into_iter().map(|product| product.price.clone()).partition_result();
        let unmatched = match prices.len() + unreadable.len() {
            0 => Some(format!("The price list names no price for {subject}")),
            1 => None,
            count => Some(format!("The price list names {count} products for {subject}, and not which of them it is")),
        };
        Self { prices, gaps: unreadable.iter().map(ToString::to_string).chain(unmatched).map(Gap::Omitted).collect() }
    }

    pub fn free(subject: &str) -> Self { Price { product: subject.to_owned(), charge: Rate::free(Currency::USD).into() }.into() }

    pub fn times(self, count: Decimal) -> Self { self.each(|price| price.times(count)) }

    pub fn of_bytes(self, bytes: NonZero<u64>) -> Self { self.each(|price| price.of_bytes(bytes)) }

    fn each(self, change: impl Fn(Price) -> Price) -> Self { Self { prices: self.prices.into_iter().map(change).collect(), ..self } }

    pub fn omit(self, parts: impl IntoIterator<Item = String>) -> Self { Self { gaps: self.gaps.into_iter().chain(parts.into_iter().map(Gap::Omitted)).collect(), ..self } }

    pub fn is_read(&self) -> bool { !self.gaps.iter().any(Gap::is_unread) }

    pub const fn is_complete(&self) -> bool { !self.prices.is_empty() && self.gaps.is_empty() }

    pub fn rate(&self) -> Result<Rate, Unrated> {
        self.gaps.is_empty().ok_or_else(|| Unrated::Unknown(self.gaps.clone()))?;
        Rate::sum(self.prices.iter().map(Price::rate))
    }

    pub fn fixed(&self) -> Option<Rate> {
        let rates = self.prices.iter().filter(|price| !price.is_metered()).map(Price::rate);
        Rate::sum(rates).ok().filter(|_| self.is_complete())
    }

    pub fn metered(&self) -> impl Iterator<Item = &Price> { self.prices.iter().filter(|price| price.is_metered()) }
}

impl From<Gap> for Estimate {
    fn from(gap: Gap) -> Self { Self { gaps: vec![gap], .. } }
}

impl From<Price> for Estimate {
    fn from(price: Price) -> Self { Self { prices: vec![price], .. } }
}

impl Sum for Estimate {
    fn sum<I: Iterator<Item = Self>>(parts: I) -> Self {
        let stated = parts.map(|part| if part == Self::default() { part.omit(["no price is known for one of the parts".to_owned()]) } else { part });
        let (prices, gaps): (Vec<_>, Vec<_>) = stated.map(|part| (part.prices, part.gaps)).unzip();
        Self { prices: prices.concat(), gaps: gaps.concat() }
    }
}

impl fmt::Display for Estimate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.prices.as_slice() {
            [] => formatter.write_str("no known price"),
            prices => write!(formatter, "{}", prices.iter().format(", ")),
        }?;
        match self.gaps.as_slice() {
            [] => Ok(()),
            gaps => write!(formatter, " ({})", gaps.iter().format("; ")),
        }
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
    pub fn attribute(&self, name: &str) -> Option<&str> { self.attributes.get(name).map(String::as_str) }

    pub fn has(&self, attribute: &str, value: &str) -> bool { self.attribute(attribute).is_some_and(|actual| actual.eq_ignore_ascii_case(value)) }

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

fn charge(tiers: &[Tier], gigabyte: Measure) -> Option<Charge> {
    let Tier { currency, unit, monthly_cap, .. } = tiers.last()?;
    let charged = tiers.iter().skip_while(|tier| tier.amount.is_zero());
    let is_consistent = tiers.is_sorted_by(|tier, next| tier.from < next.from) && charged.clone().all(|tier| (&tier.currency, &tier.unit) == (currency, unit));
    let (measure, period) = per(unit, gigabyte).filter(|_| is_consistent)?;
    let currency = currency.parse().ok()?;
    let mut rates = charged.map(|tier| TierRate { from: tier.from, amount: tier.amount }).dedup_by(|rate, next| rate.amount == next.amount);
    let amount = rates.next().map_or(Decimal::ZERO, |rate| rate.amount);
    let tiers = rates.collect_vec();
    match (period, measure) {
        (Some(period), _) if tiers.is_empty() => {
            let rate = Rate::new(amount, currency, period).ok()?;
            Some(Charge::Usage { rate: monthly_cap.map_or(Ok(rate), |cap| rate.capped(cap)).ok()?, measure })
        }
        (None, Some(measure)) => Some(Charge::Metered { currency, amount, measure, tiers }),
        (Some(_), _) | (None, None) => None,
    }
}

fn per(unit: &str, gigabyte: Measure) -> Option<(Option<Measure>, Option<Period>)> {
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
        [] | ["iops" | "gibps" | "mibps"] => None,
        ["gib" | "giby"] => Some(Measure::Gibibyte),
        ["gby"] => Some(Measure::Gigabyte),
        ["gb"] => Some(gigabyte),
        _ => return None,
    };
    Some((measure, period))
}
