use std::collections::BTreeMap;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Url;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::http::{self, gather};
use zirbana_accounts::{Provider, ProviderError};

use super::{Listing, Period, Price, Product};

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
    arm_region_name: String,
    arm_sku_name: String,
    #[serde(rename = "type")]
    price_type: String,
    is_primary_meter_region: Option<bool>,
    effective_start_date: Option<Timestamp>,
    currency_code: String,
    unit_of_measure: String,
    tier_minimum_units: Decimal,
    retail_price: Decimal,
}

impl From<Meter> for Product {
    fn from(meter: Meter) -> Self {
        let effective = meter.effective_start_date.map_or_else(String::new, |date| format!(", effective {date}"));
        let product = format!("{} / {} / {} ({}, meter {}{effective})", meter.product_name, meter.sku_name, meter.name, meter.sku_id, meter.id);
        let attributes = [("productName", meter.product_name), ("skuName", meter.sku_name), ("meterName", meter.name), ("armSkuName", meter.arm_sku_name)];
        Self {
            attributes: attributes.map(|(name, value)| (name.to_owned(), value)).into(),
            prices: vec![Price { product, currency: meter.currency_code, amount: meter.retail_price, period: Period::Hour, .. }],
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Page {
    items: Vec<Meter>,
    next_page_link: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn hourly(service: &str, region: &str, size: Option<&str>, at: Timestamp) -> Listing {
    let (client, first) = match first_page(service, region, size) {
        Ok(opened) => opened,
        Err(error) => return error.into(),
    };
    let pages = client.follow(first, |page: &mut Page| page.next_page_link.take());
    let (meters, failure) = gather(pages.map_ok(|page| stream::iter(page.items.into_iter().map(Ok))).try_flatten()).await;
    let current = meters.into_iter().filter(|meter| {
        meter.arm_region_name.eq_ignore_ascii_case(region)
            && meter.price_type == "Consumption"
            && meter.is_primary_meter_region != Some(false)
            && meter.unit_of_measure == "1 Hour"
            && meter.tier_minimum_units.is_zero()
            && meter.effective_start_date.is_none_or(|date| date <= at)
    });
    let latest = current.sorted_by_key(|meter| meter.effective_start_date).map(|meter| ((meter.sku_id.clone(), meter.id.clone(), meter.currency_code.clone()), meter)).collect::<BTreeMap<_, _>>();
    Listing { products: latest.into_values().map(Product::from).collect(), failure }
}

fn first_page(service: &str, region: &str, size: Option<&str>) -> Result<(http::Client, Url), ProviderError> {
    let equals = |field: &str, value: &str| format!("{field} eq '{}'", value.replace('\'', "''"));
    let region = region.to_ascii_lowercase();
    let terms = [("serviceName", service), ("armRegionName", &region), ("priceType", "Consumption")].into_iter().chain(size.map(|size| ("armSkuName", size)));
    let filter = terms.map(|(field, value)| equals(field, value)).join(" and ");
    let query = [("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)];
    let url = Url::parse_with_params("https://prices.azure.com/api/retail/prices", query).map_err(ProviderError::sdk(Provider::Azure, "address retail pricing"))?;
    Ok((http::Client::new(Provider::Azure, http::client()?, url.clone())?, url))
}
