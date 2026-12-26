use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::http::{Client, gather};
use zirbana_accounts::{Provider, ProviderError};

use super::{Listing, Price, Product};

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

pub async fn on_demand<'term>(service: &str, region: &str, terms: impl IntoIterator<Item = (&'term str, &'term str)>, at: Timestamp) -> Listing {
    let equal = |field: &str, value: &str| format!("{field} eq '{}'", value.replace('\'', "''"));
    let filters = [equal("serviceName", service), equal("armRegionName", &region.to_ascii_lowercase()), equal("priceType", "Consumption")];
    let filter = filters.into_iter().chain(terms.into_iter().map(|(name, value)| equal(&format!("tolower({name})"), &value.to_ascii_lowercase()))).join(" and ");
    let list = async {
        let client = Client::hosted(Provider::Azure, "https://prices.azure.com/api/retail")?;
        let mut first = client.url(["prices"])?;
        first.query_pairs_mut().extend_pairs([("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)]);
        Ok(gather(client.follow(first, |page: Page| (page.items, page.next_page_link))).await)
    };
    let (rows, failure) = list.await.unwrap_or_else(|error: ProviderError| (Vec::new(), Some(error)));
    let current = rows.into_iter().filter(|meter| meter.effective_start_date.is_none_or(|date| date <= at));
    let meters = current.into_group_map_by(|meter| (meter.sku_id.clone(), meter.id.clone(), meter.currency_code.clone()));
    let products = meters.into_iter().sorted_unstable_by(|(left, _), (right, _)| left.cmp(right)).flat_map(|(_, versions)| {
        let tiers = versions.into_iter().max_set_by_key(|tier| tier.effective_start_date);
        let has_flat_rate = tiers.iter().all(|tier| tier.tier_minimum_units.is_zero());
        tiers.into_iter().map(move |tier| product(tier, has_flat_rate))
    });
    Listing { products: products.collect(), failure }
}

fn product(meter: Meter, has_flat_rate: bool) -> Product {
    let effective = meter.effective_start_date.map_or_default(|date| format!(", effective {date}"));
    let product = format!("{} / {} / {} ({}, meter {}{effective})", meter.product_name, meter.sku_name, meter.name, meter.sku_id, meter.id);
    let limits = if has_flat_rate { String::new() } else { format!(" from {}", meter.tier_minimum_units) };
    let rate = Price::from_rate(Provider::Azure, product, (meter.retail_price, meter.currency_code), &meter.unit_of_measure, &limits);
    let attributes = [("productName", meter.product_name), ("skuName", meter.sku_name), ("meterName", meter.name), ("armSkuName", meter.arm_sku_name)];
    Product { attributes: attributes.map(|(name, value)| (name.to_owned(), value)).into(), rates: vec![rate] }
}
