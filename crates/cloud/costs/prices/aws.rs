use std::collections::BTreeMap;

use aws_types::SdkConfig;
use futures::TryStreamExt;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Provider, aws::products, http::gather};

use super::{Listing, Price, Product};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PriceListEntry {
    product: ProductDescription,
    #[serde(default)]
    terms: Terms,
}

#[derive(Deserialize)]
struct ProductDescription {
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
    dimensions: BTreeMap<String, PriceDimension>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceDimension {
    description: String,
    unit: String,
    begin_range: String,
    end_range: String,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand<'scope>(config: &'scope SdkConfig, service_code: &'scope str, terms: impl IntoIterator<Item = (&'scope str, &'scope str)>) -> Listing {
    let (products, failure) = gather(products::<PriceListEntry>(config, service_code, terms).map_ok(product)).await;
    Listing { products: products.into_iter().filter(|product| product.attributes.get("marketoption").is_none_or(|market| market == "OnDemand")).collect(), failure }
}

fn product(PriceListEntry { product: ProductDescription { attributes }, terms }: PriceListEntry) -> Product {
    let dimensions = terms.on_demand.into_values().flat_map(|term| term.dimensions);
    let rates = dimensions.flat_map(|(code, PriceDimension { description, unit, begin_range, end_range, price_per_unit })| {
        let product = format!("{description} ({code})");
        let limits = if (&*begin_range, &*end_range) == ("0", "Inf") { String::new() } else { format!(" from {begin_range} to {end_range}") };
        price_per_unit.into_iter().map(move |(currency, amount)| Price::from_rate(Provider::Aws, product.clone(), (amount, currency), &unit, &limits))
    });
    Product { attributes, rates: rates.collect() }
}
