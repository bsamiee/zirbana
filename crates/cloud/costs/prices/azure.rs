use std::collections::BTreeMap;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Url;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::http::{self, gather};
use zirbana_accounts::{Provider, ProviderError};

use super::{Charge, Period, Price};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meter {
    pub product_name: String,
    pub sku_name: String,
    sku_id: String,
    #[serde(rename = "meterName")]
    pub name: String,
    #[serde(rename = "meterId")]
    id: String,
    arm_region_name: String,
    pub arm_sku_name: String,
    #[serde(rename = "type")]
    price_type: String,
    is_primary_meter_region: Option<bool>,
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

pub async fn hourly(service: &str, region: &str, sku: Option<&str>, at: Timestamp, bills: impl Fn(&Meter) -> bool) -> (BTreeMap<String, Vec<Price>>, Option<ProviderError>) {
    let (meters, failure) = match first_page(service, region, sku).and_then(|url| Ok((http::Client::new(PROVIDER, http::client()?, url.clone())?, url))) {
        Ok((client, url)) => gather(client.follow(url, |page: &mut Page| page.next_page_link.take()).map_ok(|page| stream::iter(page.items.into_iter().map(Ok))).try_flatten()).await,
        Err(error) => (Vec::new(), Some(error)),
    };
    let current = meters.into_iter().filter(|meter| {
        meter.arm_region_name.eq_ignore_ascii_case(region)
            && meter.price_type == "Consumption"
            && meter.is_primary_meter_region != Some(false)
            && meter.unit_of_measure == "1 Hour"
            && meter.tier_minimum_units.is_zero()
            && meter.effective_start_date.is_none_or(|date| date <= at)
            && bills(meter)
    });
    let latest = current.sorted_by_key(|meter| meter.effective_start_date).map(|meter| ((meter.sku_id.clone(), meter.id.clone(), meter.currency_code.clone()), meter)).collect::<BTreeMap<_, _>>();
    let prices = latest.into_values().map(|meter| {
        let effective = meter.effective_start_date.map_or_else(String::new, |date| format!(", effective {date}"));
        let product = format!("{} / {} / {} ({}, meter {}{effective})", meter.product_name, meter.sku_name, meter.name, meter.sku_id, meter.id);
        (meter.arm_sku_name.to_ascii_lowercase(), Price::public(product, meter.currency_code, meter.retail_price, Charge::Usage, Period::Hour))
    });
    (prices.into_group_map().into_iter().collect(), failure)
}

fn first_page(service: &str, region: &str, sku: Option<&str>) -> Result<Url, ProviderError> {
    let quoted = |text: &str| text.replace('\'', "''");
    let sku = sku.map_or_else(String::new, |sku| format!(" and armSkuName eq '{}'", quoted(sku)));
    let filter = format!("serviceName eq '{}' and armRegionName eq '{}'{sku} and priceType eq 'Consumption'", quoted(service), quoted(region));
    let mut url = Url::parse("https://prices.azure.com/api/retail/prices").map_err(ProviderError::sdk(PROVIDER, "address retail pricing"))?;
    url.query_pairs_mut().append_pair("api-version", "2023-01-01-preview").append_pair("meterRegion", "'primary'").append_pair("$filter", &filter);
    Ok(url)
}
