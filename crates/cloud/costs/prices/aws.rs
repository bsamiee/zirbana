use std::collections::BTreeMap;

use aws_types::SdkConfig;
use futures::TryStreamExt;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::Provider;
use zirbana_accounts::aws::products;
use zirbana_accounts::http::gather;

use super::{Listing, Measure, Period, Price, Product};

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
        let flat = measured(&unit).filter(|_| begin_range == "0" && end_range == "Inf");
        price_per_unit.into_iter().map(move |(currency, amount)| Price::read(Provider::Aws, product.clone(), currency, amount, flat, format_args!("{unit} from {begin_range} to {end_range}")))
    });
    Product { attributes, rates: rates.collect() }
}

fn measured(unit: &str) -> Option<(Measure, Period)> {
    match unit.to_ascii_lowercase().trim_end_matches('s') {
        "hr" | "hour" => Some((Measure::Item, Period::Hour)),
        "mo" | "month" => Some((Measure::Item, Period::Month)),
        "gb-hr" | "gb-hour" => Some((Measure::Gibibyte, Period::Hour)),
        "gb-mo" | "gb-month" => Some((Measure::Gibibyte, Period::Month)),
        _ => None,
    }
}
