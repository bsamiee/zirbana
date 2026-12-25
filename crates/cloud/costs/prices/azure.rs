use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::http::{Client, gather};
use zirbana_accounts::{Provider, ProviderError};

use super::{Listing, Measure, Period, Price, Product};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    product_name: String,
    sku_name: String,
    sku_id: String,
    #[serde(rename = "meterName")]
    name: String,
    #[serde(rename = "meterId")]
    id: String,
    arm_sku_name: String,
    effective_start_date: Option<Timestamp>,
    currency_code: String,
    unit_of_measure: String,
    tier_minimum_units: Decimal,
    retail_price: Decimal,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    items: Vec<Meter>,
    next_page_link: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn on_demand(service: &str, region: &str, attribute: Option<(&str, &str)>, at: Timestamp) -> Listing {
    let (pages, failure) = pages(service, region, attribute).await.unwrap_or_else(|error| (Vec::new(), Some(error)));
    let started = pages.into_iter().flat_map(|page| page.items).filter(|meter| meter.effective_start_date.is_none_or(|date| date <= at));
    let meters = started.into_group_map_by(|meter| (meter.sku_id.clone(), meter.id.clone(), meter.currency_code.clone())).into_iter().collect::<BTreeMap<_, _>>();
    let products = meters.into_values().flat_map(|rows| {
        let tiers = rows.into_iter().max_set_by_key(|tier| tier.effective_start_date);
        let is_flat = tiers.iter().all(|tier| tier.tier_minimum_units.is_zero());
        tiers.into_iter().map(move |tier| product(tier, is_flat))
    });
    Listing { products: products.collect(), failure }
}

fn product(meter: Meter, is_flat: bool) -> Product {
    let effective = meter.effective_start_date.map_or_default(|date| format!(", effective {date}"));
    let product = format!("{} / {} / {} ({}, meter {}{effective})", meter.product_name, meter.sku_name, meter.name, meter.sku_id, meter.id);
    let measured = match meter.unit_of_measure.as_str() {
        "1 Hour" | "1/Hour" => Some((Measure::Item, Period::Hour)),
        "1/Month" => Some((Measure::Item, Period::Month)),
        "1 GiB Hour" | "1 GiB/Hour" => Some((Measure::Gibibyte, Period::Hour)),
        _ => None,
    };
    let rate =
        Price::read(Provider::Azure, product, meter.currency_code, meter.retail_price, measured.filter(|_| is_flat), format_args!("{} from {}", meter.unit_of_measure, meter.tier_minimum_units));
    let attributes = [("productName", meter.product_name), ("skuName", meter.sku_name), ("meterName", meter.name), ("armSkuName", meter.arm_sku_name)];
    Product { attributes: attributes.map(|(name, value)| (name.to_owned(), value)).into(), rates: vec![rate] }
}

async fn pages(service: &str, region: &str, attribute: Option<(&str, &str)>) -> Result<(Vec<Page>, Option<ProviderError>), ProviderError> {
    let terms = [("serviceName".to_owned(), service.to_owned()), ("armRegionName".to_owned(), region.to_ascii_lowercase()), ("priceType".to_owned(), "Consumption".to_owned())];
    let terms = terms.into_iter().chain(attribute.map(|(name, value)| (format!("tolower({name})"), value.to_ascii_lowercase())));
    let filter = terms.map(|(field, value)| format!("{field} eq '{}'", value.replace('\'', "''"))).join(" and ");
    let client = Client::hosted(Provider::Azure, "https://prices.azure.com/api/retail")?;
    let mut first = client.url(["prices"])?;
    first.query_pairs_mut().extend_pairs([("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)]);
    Ok(gather(client.follow(first, |page: &mut Page| page.next_page_link.take())).await)
}
