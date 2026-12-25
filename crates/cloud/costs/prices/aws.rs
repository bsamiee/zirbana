use std::collections::BTreeMap;

use aws_types::SdkConfig;
use futures::TryStreamExt;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::Provider;
use zirbana_accounts::aws::products;
use zirbana_accounts::http::gather;

use super::{Listing, Price, Product};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Listed {
    product: Described,
    #[serde(default)]
    terms: Terms,
}

#[derive(Deserialize)]
struct Described {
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
    dimensions: BTreeMap<String, Rate>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rate {
    description: String,
    unit: String,
    begin_range: String,
    end_range: String,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand<'scope>(config: &'scope SdkConfig, service_code: &'scope str, terms: impl IntoIterator<Item = (&'scope str, &'scope str)>) -> Listing {
    let (products, failure) = gather(products::<Listed>(config, service_code, terms).map_ok(product)).await;
    let plain = products.into_iter().filter(|product| product.attributes.get("marketoption").is_none_or(|sold| sold == "OnDemand"));
    Listing { products: plain.collect(), failure }
}

fn product(Listed { product: Described { attributes }, terms }: Listed) -> Product {
    let dimensions = terms.on_demand.into_values().flat_map(|term| term.dimensions);
    let rates = dimensions.flat_map(|(code, Rate { description, unit, begin_range, end_range, price_per_unit })| {
        let product = format!("{description} ({code})");
        let limits = if (&*begin_range, &*end_range) == ("0", "Inf") { String::new() } else { format!(" from {begin_range} to {end_range}") };
        price_per_unit.into_iter().map(move |(currency, amount)| Price::read(Provider::Aws, product.clone(), (amount, currency), &unit, &limits))
    });
    Product { attributes, rates: rates.collect() }
}
