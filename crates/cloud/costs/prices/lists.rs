use core::{fmt::Debug, iter};
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use zirbana_accounts::{Cache, ProviderError};

use super::{Charge, Price, Product, Quantity};
use crate::{Gap, Partial};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait PriceList: Debug + Send + Sync {
    fn cache(&self) -> &Cache;
    async fn read(&self, query: Query<'_>, day: Date) -> Result<Vec<Product>, ProviderError>;

    async fn products(&self, query: Query<'_>, at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let day = day(at);
        self.cache().get(&format!("{query:?} on {day}"), async || self.read(query, day).await.map(Arc::from)).await
    }

    async fn meters(&self, query: Query<'_>, attribute: &str, at: Timestamp) -> Result<Meters, ProviderError> {
        Ok(Meters::by(self.products(query, at).await?, |product| product.attribute(attribute), str::to_ascii_lowercase))
    }

    async fn price(&self, query: Query<'_>, quantity: Quantity, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
        let subject = iter::once(query.service).chain(query.terms.iter().map(|(_, value)| *value)).join(" / ");
        Ok(Partial::of(&subject, self.products(query, at).await?.iter(), quantity))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Query<'query> {
    pub service: &'query str,
    pub region: Option<&'query str> = None,
    pub terms: &'query [(&'query str, &'query str)] = &[],
}

impl Query<'_> {
    pub fn selects(&self, product: &Product) -> bool { self.region.is_none_or(|region| product.is_sold_in(region)) && self.terms.iter().all(|(attribute, value)| product.has(attribute, value)) }
}

#[derive(Debug)]
pub struct Meters {
    products: Arc<[Product]>,
    names: HashMap<String, Vec<usize>>,
    key: fn(&str) -> String,
}

impl Meters {
    pub fn by(products: Arc<[Product]>, name: impl Fn(&Product) -> Option<&str>, key: fn(&str) -> String) -> Self {
        let names = products.iter().enumerate().filter_map(|(index, product)| Some((key(name(product)?), index))).into_group_map();
        Self { products, names, key }
    }

    pub fn subjects(&self) -> impl Iterator<Item = &str> { self.names.keys().map(String::as_str) }
    pub fn contains(&self, name: &str) -> bool { self.names.contains_key(&(self.key)(name)) }

    pub fn estimate(&self, name: &str, quantity: impl Into<Option<Quantity>>) -> Partial<Price> {
        let Some(quantity) = quantity.into() else { return Gap::Omitted(format!("the order leaves out how much it takes of {name}, which is billed too")).into() };
        let matches = self.names.get(&(self.key)(name)).into_iter().flatten().filter_map(|&index| self.products.get(index));
        Partial::of(name, matches, quantity)
    }

    pub fn total(&self, name: &str, parts: &[(String, Quantity)]) -> Partial<Price> {
        let prices = parts.iter().map(|(meter, quantity)| self.estimate(meter, *quantity)).collect::<Partial<Price>>();
        let total = |cost| Price { product: format!("{name} ({})", parts.iter().map(|(meter, _)| meter).format(", ")), charge: Charge::Usage { cost } };
        prices.cost().map(total).map_or(prices, Partial::from)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn day(at: Timestamp) -> Date { TimeZone::UTC.to_datetime(at).date() }
