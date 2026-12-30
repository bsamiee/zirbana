use core::future::ready;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use zirbana_accounts::aws::{Account, products};
use zirbana_accounts::{Cache, ProviderError};

use super::{Measure, Price, PriceList, Product, Query, Tier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Entry {
    product: Description,
    #[serde(default)]
    terms: Value,
}

#[derive(Deserialize)]
struct Description {
    #[serde(default)]
    sku: String,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct Terms {
    #[serde(rename = "OnDemand", default)]
    on_demand: BTreeMap<String, OnDemand>,
}

#[derive(Deserialize)]
struct OnDemand {
    #[serde(rename = "priceDimensions")]
    dimensions: BTreeMap<String, Dimension>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dimension {
    description: String,
    unit: String,
    begin_range: Decimal,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Account {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let terms = query.terms.iter().copied().chain(query.region.map(|region| ("regionCode", region)));
        let listed = products::<Entry>(self.config(), query.service, terms).map_ok(Product::from);
        listed.try_filter(|product| ready(product.attribute("marketoption").is_none_or(|market| market == "OnDemand"))).try_collect().await
    }
}

impl From<Entry> for Product {
    fn from(Entry { product: Description { sku, attributes }, terms }: Entry) -> Self {
        let dimensions = Terms::deserialize(terms).unwrap_or_default().on_demand.into_values().flat_map(|term| term.dimensions).collect_vec();
        let name = dimensions.first().map_or(sku, |(code, dimension)| format!("{} ({code})", dimension.description));
        let tiers = dimensions.into_iter().flat_map(|(_, Dimension { unit, begin_range: from, price_per_unit, .. })| {
            price_per_unit.into_iter().map(move |(currency, amount)| Tier { from, amount, currency, unit: unit.clone(), monthly_cap: None })
        });
        let regions = attributes.get("regionCode").map(|region| [region.clone()].into());
        Self { attributes, regions, price: Price::listed(name, Measure::Gibibyte, tiers) }
    }
}
