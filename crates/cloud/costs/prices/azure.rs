use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Cache, Provider, ProviderError, azure, http};

use super::{Measure, Price, PriceList, Product, Query};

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

#[derive(Debug, Clone)]
pub struct RetailPrices {
    api: http::Client,
    cache: Cache,
}

impl RetailPrices {
    pub fn connect() -> Result<Self, ProviderError> { Ok(Self { api: http::Client::hosted(Provider::Azure, "https://prices.azure.com/api/retail")?, cache: Cache::default() }) }

    async fn meters(&self, query: Query<'_>) -> Result<Arc<[Meter]>, ProviderError> {
        let equal = |field: &str, value: &str| format!("{field} eq '{}'", value.replace('\'', "''"));
        let region = query.region.map(|region| equal("armRegionName", &region.to_ascii_lowercase()));
        let terms = query.terms.iter().map(|(field, value)| equal(&format!("tolower({field})"), &value.to_ascii_lowercase()));
        let filter = [equal("serviceName", query.service), equal("priceType", "Consumption")].into_iter().chain(region).chain(terms).join(" and ");
        let read = async || {
            let mut first = self.api.url(["prices"])?;
            first.query_pairs_mut().extend_pairs([("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)]);
            self.api.follow(first, |page: Page| (page.items, page.next_page_link)).try_collect::<Vec<_>>().await.map(Arc::from)
        };
        self.cache.get(&filter, read).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for RetailPrices {
    async fn products(&self, query: Query<'_>, at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let meters = self.meters(query).await?;
        let current = meters.iter().filter(|meter| meter.effective_start_date.is_none_or(|date| date <= at));
        let versions = current.into_group_map_by(|meter| (&meter.sku_id, &meter.id, &meter.currency_code));
        let products = versions.into_iter().sorted_unstable_by_key(|(key, _)| *key).flat_map(|(_, versions)| {
            let tiers = versions.into_iter().max_set_by_key(|tier| tier.effective_start_date);
            let has_flat_rate = tiers.iter().all(|tier| tier.tier_minimum_units.is_zero());
            tiers.into_iter().map(move |tier| product(tier, query.region, has_flat_rate))
        });
        Ok(products.collect())
    }
}

#[async_trait]
impl PriceList for azure::Client {
    async fn products(&self, query: Query<'_>, at: Timestamp) -> Result<Arc<[Product]>, ProviderError> { self.cache.get("", async || RetailPrices::connect()).await?.products(query, at).await }
}

fn product(meter: &Meter, region: Option<&str>, has_flat_rate: bool) -> Product {
    let effective = meter.effective_start_date.map_or_default(|date| format!(", effective {date}"));
    let limits = if has_flat_rate { String::new() } else { format!(" from {}", meter.tier_minimum_units) };
    let title = format!("{} / {} / {} ({}, meter {}{effective})", meter.product_name, meter.sku_name, meter.name, meter.sku_id, meter.id);
    let rate = Price::from_rate(Provider::Azure, Measure::Gibibyte, title, (meter.retail_price, meter.currency_code.clone()), &meter.unit_of_measure, &limits);
    let attributes = [("productName", &meter.product_name), ("skuName", &meter.sku_name), ("meterName", &meter.name), ("armSkuName", &meter.arm_sku_name)];
    Product { attributes: attributes.map(|(name, value)| (name.to_owned(), value.clone())).into(), regions: region.map(|region| [region.to_owned()].into()), rates: vec![rate] }
}
