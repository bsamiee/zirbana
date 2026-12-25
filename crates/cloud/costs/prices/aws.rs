use core::future::ready;
use std::collections::BTreeMap;

use aws_types::SdkConfig;
use futures::TryStreamExt;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::aws::products;
use zirbana_accounts::http::gather;
use zirbana_accounts::{Provider, ProviderError};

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
    fn from(Listed { product: Described { attributes }, terms }: Listed) -> Self {
        let dimensions = terms.on_demand.into_values().flat_map(|term| term.dimensions);
        let rates = dimensions.flat_map(|(code, Rate { description, unit, begin_range, end_range, price_per_unit })| {
            let product = format!("{description} ({code})");
            let flat = measured(&unit).filter(|_| begin_range == "0" && end_range == "Inf");
            price_per_unit.into_iter().map(move |(currency, amount)| match flat {
                Some((measure, period)) => Ok(Price { product: product.clone(), currency, amount, measure, period, .. }),
                None => Err(ProviderError::sdk(Provider::Aws, "read a price")(format!("{product}: {amount} {currency} per {unit} from {begin_range} to {end_range}"))),
            })
        });
        Self::new(attributes, rates)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand<'scope>(config: &'scope SdkConfig, service_code: &'scope str, terms: impl IntoIterator<Item = (&'scope str, &'scope str)>) -> Listing {
    let listed = products::<Listed>(config, service_code, terms).map_ok(Product::from);
    gather(listed.try_filter(|product| ready(!product.attributes.contains_key("marketoption") || product.has("marketoption", "OnDemand")))).await.into()
}

fn measured(unit: &str) -> Option<(Measure, Period)> {
    let (measure, period) = unit.rsplit_once('-').unwrap_or(("", unit));
    let measure = match measure {
        "" => Some(Measure::Item),
        "GB" => Some(Measure::Gibibyte),
        _ => None,
    };
    let period = match period.to_ascii_lowercase().as_str() {
        "hr" | "hrs" | "hour" | "hours" => Some(Period::Hour),
        "mo" | "month" | "months" => Some(Period::Month),
        _ => None,
    };
    measure.zip(period)
}
