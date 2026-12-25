use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Url;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::http::{self, gather};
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

impl Meter {
    fn product(self, is_flat: bool) -> Product {
        let effective = self.effective_start_date.map_or_else(String::new, |date| format!(", effective {date}"));
        let product = format!("{} / {} / {} ({}, meter {}{effective})", self.product_name, self.sku_name, self.name, self.sku_id, self.id);
        let measure = match self.unit_of_measure.as_str() {
            "1 Hour" | "1/Hour" => Some(Measure::Item),
            "1 GiB Hour" | "1 GiB/Hour" => Some(Measure::Gibibyte),
            _ => None,
        };
        let (currency, amount) = (self.currency_code, self.retail_price);
        let rate = match measure.filter(|_| is_flat) {
            Some(measure) => Ok(Price { product, currency, amount, measure, period: Period::Hour, .. }),
            None => Err(ProviderError::sdk(Provider::Azure, "read a price")(format!("{product}: {amount} {currency} per {} from {}", self.unit_of_measure, self.tier_minimum_units))),
        };
        let attributes = [("productName", self.product_name), ("skuName", self.sku_name), ("meterName", self.name), ("armSkuName", self.arm_sku_name)];
        Product::new(attributes.map(|(name, value)| (name.to_owned(), value)).into(), [rate])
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
    let (pages, failure) = gather(client.follow(first, |page: &mut Page| page.next_page_link.take())).await;
    let started = pages.into_iter().flat_map(|page| page.items).filter(|meter| meter.effective_start_date.is_none_or(|date| date <= at));
    let meters = started.into_group_map_by(|meter| (meter.sku_id.clone(), meter.id.clone(), meter.currency_code.clone())).into_iter().collect::<BTreeMap<_, _>>();
    let products = meters.into_values().flat_map(|rows| {
        let tiers = rows.into_iter().max_set_by_key(|tier| tier.effective_start_date);
        let is_flat = tiers.iter().all(|tier| tier.tier_minimum_units.is_zero());
        tiers.into_iter().map(move |tier| tier.product(is_flat))
    });
    Listing { products: products.collect(), failure }
}

fn first_page(service: &str, region: &str, size: Option<&str>) -> Result<(http::Client, Url), ProviderError> {
    let equals = |field: &str, value: &str| format!("{field} eq '{}'", value.replace('\'', "''"));
    let (region, size) = (region.to_ascii_lowercase(), size.map(str::to_ascii_lowercase));
    let terms = [("serviceName", service), ("armRegionName", &region), ("priceType", "Consumption")].into_iter().chain(size.as_deref().map(|size| ("tolower(armSkuName)", size)));
    let filter = terms.map(|(field, value)| equals(field, value)).join(" and ");
    let query = [("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)];
    let url = Url::parse_with_params("https://prices.azure.com/api/retail/prices", query).map_err(ProviderError::sdk(Provider::Azure, "address retail pricing"))?;
    Ok((http::Client::new(Provider::Azure, http::client()?, url.clone())?, url))
}
