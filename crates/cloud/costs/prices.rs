use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools, chain};
use rust_decimal::{Decimal, serde::float, serde::float_option};
use serde::{Deserialize, Serialize};

use crate::rates::{Cost, Currency, Period, Rate};
use crate::{Gap, Incomplete, Partial};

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

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ESTIMATES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{product} {charge}")]
pub struct Price {
    pub product: String,
    #[serde(flatten)]
    pub charge: Charge,
}

impl Price {
    pub fn free(product: impl fmt::Display) -> Self {
        Self { product: product.to_string(), charge: Charge::Usage { cost: Cost { currency: Currency::USD, hourly: Decimal::ZERO, monthly: Decimal::ZERO } } }
    }

    pub fn cost(&self) -> Result<Option<Cost>, CostError> {
        match &self.charge {
            Charge::Usage { cost } => Ok(Some(*cost)),
            Charge::Metered { .. } => Ok(None),
            Charge::Prepaid { terms } => terms.iter().exactly_one().map(|term| Some(term.cost())).map_err(|terms| CostError::Terms(terms.len())),
        }
    }
}

impl From<Price> for Partial<Price> {
    fn from(price: Price) -> Self { Self { items: vec![price], ..Self::default() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(tag = "charge", rename_all = "lowercase")]
pub enum Charge {
    #[display("{cost}")]
    Usage {
        #[serde(flatten)]
        cost: Cost,
    },
    #[display("{price}")]
    #[schemars(description = "Charged for what is stored, sent or used.")]
    Metered {
        #[serde(flatten)]
        price: UnitPrice,
    },
    #[display("{} paid ahead", terms.iter().format(" or "))]
    Prepaid { terms: Vec<Term> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Term {
    #[schemars(description = "Name of the term in an order.")]
    pub id: String,
    pub currency: Currency,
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
    fn cost(&self) -> Cost { Rate { amount: self.amount / Decimal::from(self.count.get()), currency: self.currency, per: self.period }.into() }
}

impl fmt::Display for Term {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { currency, amount, first_amount, count, period, .. } = self;
        write!(out, "{} {currency} per ", amount.normalize())?;
        if count.get() == 1 { write!(out, "{period}") } else { write!(out, "{count} {period}s") }?;
        first_amount.iter().try_for_each(|first| write!(out, " ({} {currency} for the first)", first.normalize()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CostError {
    #[error("no price is known")]
    Unknown(#[from] Incomplete),
    #[error("it is charged for what is stored, sent or used, and nobody stated how much")]
    Metered,
    #[error("it is paid ahead for one of {_0} terms, and the order names none")]
    Terms(usize),
    #[error("its parts are charged in {_0} and in {_1}")]
    Currencies(Currency, Currency),
}

// --- [LISTS]

#[derive(Debug, Clone)]
pub struct Product {
    pub name: String,
    pub attributes: BTreeMap<String, String> = BTreeMap::new(),
    pub regions: Option<BTreeSet<String>> = None,
    pub unit_price: Option<UnitPrice>,
}

impl Product {
    pub fn attribute(&self, name: &str) -> Option<&str> { self.attributes.get(name).map(String::as_str) }
    pub fn has(&self, attribute: &str, value: &str) -> bool { self.attribute(attribute).is_some_and(|actual| actual.eq_ignore_ascii_case(value)) }
    pub fn is_sold_in(&self, region: &str) -> bool { self.regions.as_ref().is_none_or(|regions| regions.contains(region)) }

    pub fn price(&self, quantity: Quantity) -> Partial<Price> {
        let price = self.unit_price.clone().map(|price| Price { product: self.name.clone(), charge: price.charge(quantity) });
        price.ok_or_else(|| Gap::Omitted(format!("{} has no rate in the price list that can be read", self.name))).into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UnitPrice {
    pub currency: Currency,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(description = "Size of a unit. Without one, a unit is a piece.")]
    pub measure: Option<Measure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(description = "Time that the amount pays for. Without one, it is due once, whenever that is.")]
    pub per: Option<Period>,
    #[schemars(description = "Amounts for a unit, in the order of the units from which they count.")]
    pub tiers: Vec<Tier>,
}

impl UnitPrice {
    pub fn listed<'list>(gigabyte: Measure, rows: impl IntoIterator<Item = (Tier, &'list str, &'list str)>) -> Option<Self> {
        let (tiers, units): (Vec<_>, Vec<_>) = rows.into_iter().sorted_by_key(|(tier, ..)| tier.from).map(|(tier, currency, unit)| (tier, (currency, unit))).unzip();
        let (currency, unit) = units.into_iter().all_equal_value().ok()?;
        let (measure, per) = unit_of(unit, gigabyte)?;
        let allowance = tiers.iter().take_while(|tier| tier.amount.is_zero()).count().min(tiers.len() - 1);
        let is_ordered = tiers.is_sorted_by(|tier, next| tier.from < next.from);
        let charged = tiers.into_iter().skip(allowance).dedup_by(|tier, next| tier.amount == next.amount);
        is_ordered.then_some(Self { currency: currency.parse().ok()?, measure, per, tiers: charged.collect() })
    }

    fn charge(self, quantity: Quantity) -> Charge {
        match (self.tiers.as_slice(), self.per, quantity.units(self.measure)) {
            (&[Tier { amount, monthly_cap, .. }], Some(per), Some(units)) => {
                let rate = Rate { amount, currency: self.currency, per };
                Charge::Usage { cost: monthly_cap.into_iter().fold(Cost::from(rate), Cost::capped).times(units) }
            }
            _ => Charge::Metered { price: self },
        }
    }
}

impl fmt::Display for UnitPrice {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unit = chain!(self.measure.map(|measure| measure.to_string()), self.per.map(|period| period.to_string())).join(" and ");
        let tiers = self.tiers.iter().format_with(", ", |tier, write| {
            write(&format_args!("{} {} per {unit}", tier.amount.normalize(), self.currency))?;
            tier.monthly_cap.iter().try_for_each(|cap| write(&format_args!(" up to {} a month", cap.normalize())))?;
            if tier.from.is_zero() { Ok(()) } else { write(&format_args!(" above {}", tier.from.normalize())) }
        });
        write!(out, "{tiers}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Tier {
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64", description = "Units from which the amount counts.")]
    pub from: Decimal,
    #[serde(serialize_with = "float::serialize")]
    #[schemars(with = "f64")]
    pub amount: Decimal,
    #[serde(serialize_with = "float_option::serialize", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<f64>", description = "Most that a unit costs in a whole month.")]
    pub monthly_cap: Option<Decimal> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    Pieces(Decimal),
    Bytes(Decimal),
    Metered,
}

impl Quantity {
    pub const ONE: Self = Self::Pieces(Decimal::ONE);

    pub fn capacity(bytes: NonZero<u64>) -> Self { Self::Bytes(Decimal::from(bytes.get().div_ceil(Measure::Gibibyte.bytes())) * Decimal::from(Measure::Gibibyte.bytes())) }

    fn units(self, measure: Option<Measure>) -> Option<Decimal> {
        match (self, measure) {
            (Self::Pieces(count), None) => Some(count),
            (Self::Bytes(bytes), Some(measure)) => Some(bytes / Decimal::from(measure.bytes())),
            (Self::Pieces(_) | Self::Bytes(_) | Self::Metered, _) => None,
        }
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
    const fn bytes(self) -> u64 {
        match self {
            Self::Gibibyte => 1 << 30,
            Self::Gigabyte => 1_000_000_000,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partial<Price> {
    pub fn of<'list>(subject: &str, products: impl IntoIterator<Item = &'list Product>, quantity: Quantity) -> Self {
        let prices = products.into_iter().map(|product| product.price(quantity)).collect_vec();
        let unmatched = match prices.len() {
            0 => Some(format!("The price list names no price for {subject}")),
            1 => None,
            count => Some(format!("The price list names {count} products for {subject}, and not which of them it is")),
        };
        prices.into_iter().collect::<Self>().omit(unmatched)
    }

    pub fn cost(&self) -> Result<Cost, CostError> {
        let costs = self.whole()?.iter().map(|price| price.cost()?.ok_or(CostError::Metered)).collect::<Result<Vec<_>, _>>()?;
        match Cost::totals(costs).as_slice() {
            [] => Err(Incomplete(BTreeSet::new()).into()),
            [cost] => Ok(*cost),
            [first, second, ..] => Err(CostError::Currencies(first.currency, second.currency)),
        }
    }

    pub fn fixed(&self) -> Result<Vec<Cost>, CostError> { self.whole()?.iter().filter_map(|price| price.cost().transpose()).collect::<Result<Vec<_>, _>>().map(Cost::totals) }
}

fn unit_of(text: &str, gigabyte: Measure) -> Option<(Option<Measure>, Option<Period>)> {
    let text = text.to_ascii_lowercase();
    let words = text.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|word| !matches!(*word, "" | "1" | "gibps" | "iops" | "item" | "mibps" | "per"));
    let unit = words.map(|word| match word {
        "gb" => Some(Either::Left(gigabyte)),
        "gby" => Some(Either::Left(Measure::Gigabyte)),
        "gib" | "giby" => Some(Either::Left(Measure::Gibibyte)),
        "s" | "second" | "seconds" => Some(Either::Right(Period::Second)),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(Either::Right(Period::Hour)),
        "d" | "day" | "days" => Some(Either::Right(Period::Day)),
        "mo" | "month" | "months" => Some(Either::Right(Period::Month)),
        _ => None,
    });
    match unit.collect::<Option<Vec<_>>>()?.as_slice() {
        [Either::Left(measure)] => Some((Some(*measure), None)),
        [Either::Right(period)] => Some((None, Some(*period))),
        [Either::Left(measure), Either::Right(period)] => Some((Some(*measure), Some(*period))),
        _ => None,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "accounts")]
pub use lists::{PriceList, Query};
