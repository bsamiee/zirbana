use std::collections::BTreeMap;

use aws_types::SdkConfig;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::aws::products;

use super::{Charge, Measure, Period, Price};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Product {
    pub attributes: BTreeMap<String, String>,
    pub prices: Vec<Price>,
}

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

impl Rate {
    fn prices(self, code: &str) -> impl Iterator<Item = Price> + use<> {
        let billed = match self.unit.as_str() {
            "Hrs" => Some((Measure::Item, Period::Hour)),
            "GB-Mo" => Some((Measure::Gibibyte, Period::Month)),
            _ => None,
        };
        let product = format!("{} ({code})", self.description);
        let is_flat = self.begin_range == "0" && self.end_range == "Inf";
        billed.filter(|_| is_flat).into_iter().flat_map(move |(measure, period)| {
            let product = product.clone();
            self.price_per_unit.clone().into_iter().map(move |(currency, amount)| Price { measure, ..Price::public(product.clone(), currency, amount, Charge::Usage, period) })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand<'filter>(config: &SdkConfig, service_code: &str, terms: impl IntoIterator<Item = (&'filter str, &'filter str)>) -> Result<Vec<Product>, ProviderError> {
    let listed = products::<Listed>(config, service_code, terms).await?;
    Ok(listed
        .into_iter()
        .map(|Listed { product, terms: offered }| {
            let rates = offered.on_demand.into_values().flat_map(|term| term.dimensions);
            Product { attributes: product.attributes, prices: rates.flat_map(|(code, rate)| rate.prices(&code)).collect() }
        })
        .collect())
}
