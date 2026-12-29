use core::future::ready;
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::aws::{Account, products};
use zirbana_accounts::{Provider, ProviderError};

use super::{Measure, Price, PriceList, Product, Query};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Entry {
    product: Description,
    #[serde(default)]
    terms: Terms,
}

#[derive(Deserialize)]
struct Description {
    #[serde(default)]
    attributes: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct Terms {
    #[serde(rename = "OnDemand", default)]
    on_demand: BTreeMap<String, Term>,
}

#[derive(Deserialize)]
struct Term {
    #[serde(rename = "priceDimensions")]
    dimensions: BTreeMap<String, Dimension>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dimension {
    description: String,
    unit: String,
    begin_range: String,
    end_range: String,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Account {
    async fn products(&self, query: Query<'_>, _: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let read = async || {
            let terms = query.terms.iter().copied().chain(query.region.map(|region| ("regionCode", region)));
            let entries = products::<Entry>(self.config(), query.service, terms).map_ok(product);
            let on_demand = entries.try_filter(|product| ready(product.attribute("marketoption").is_none_or(|market| market == "OnDemand")));
            on_demand.try_collect::<Vec<_>>().await.map(Arc::from)
        };
        self.cache.get(&format!("{query:?}"), read).await
    }
}

fn product(Entry { product: Description { attributes }, terms }: Entry) -> Product {
    let dimensions = terms.on_demand.into_values().flat_map(|term| term.dimensions);
    let rates = dimensions.flat_map(|(code, Dimension { description, unit, begin_range, end_range, price_per_unit })| {
        let product = format!("{description} ({code})");
        let limits = if (&*begin_range, &*end_range) == ("0", "Inf") { String::new() } else { format!(" from {begin_range} to {end_range}") };
        price_per_unit.into_iter().map(move |(currency, amount)| Price::from_rate(Provider::Aws, Measure::Gibibyte, product.clone(), (amount, currency), &unit, &limits))
    });
    let regions = attributes.get("regionCode").map(|region| [region.clone()].into());
    Product { attributes, regions, rates: rates.collect() }
}
