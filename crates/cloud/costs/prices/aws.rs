use std::collections::BTreeMap;

use aws_types::SdkConfig;
use futures::TryStreamExt;
use rust_decimal::Decimal;
use serde::Deserialize;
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

impl From<Listed> for Product {
    fn from(listed: Listed) -> Self {
        let rates = listed.terms.on_demand.into_values().flat_map(|term| term.dimensions);
        let flat = rates.filter(|(_, rate)| rate.begin_range == "0" && rate.end_range == "Inf").filter_map(|(code, rate)| {
            let (measure, period) = match rate.unit.as_str() {
                "Hrs" => (Measure::Item, Period::Hour),
                "GB-Mo" => (Measure::Gibibyte, Period::Month),
                _ => return None,
            };
            let product = format!("{} ({code})", rate.description);
            Some(rate.price_per_unit.into_iter().map(move |(currency, amount)| Price { product: product.clone(), currency, amount, measure, period, .. }))
        });
        Self { attributes: listed.product.attributes, prices: flat.flatten().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand<'scope>(config: &'scope SdkConfig, service_code: &'scope str, terms: impl IntoIterator<Item = (&'scope str, &'scope str)>) -> Listing {
    gather(products::<Listed>(config, service_code, terms).map_ok(Product::from)).await.into()
}
