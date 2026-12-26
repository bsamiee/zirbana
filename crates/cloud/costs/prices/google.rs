use std::sync::Arc;

use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{Sku, geo_taxonomy};
use rust_decimal::{Decimal, prelude::FromPrimitive};
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Provider, ProviderError};

use super::Price;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn skus(client: &Client, service: &str, currency: &str) -> Result<Arc<[Sku]>, ProviderError> {
    let read = async || {
        let catalog = client.open(CloudCatalog::builder()).await?;
        let skus = items(catalog.list_skus().set_parent(format!("services/{service}")).set_currency_code(currency).by_item());
        skus.try_collect::<Vec<_>>().await.map(Arc::from).map_err(ProviderError::sdk(Provider::Google, "read the Cloud Billing catalog"))
    };
    client.cache.get(&format!("{service}/{currency}"), read).await
}

#[must_use]
pub fn covers(sku: &Sku, region: &str) -> bool {
    let geography = sku.geo_taxonomy.as_ref();
    let mut regions = sku.service_regions.iter().chain(geography.into_iter().flat_map(|geography| &geography.regions));
    geography.is_some_and(|geography| geography.r#type == geo_taxonomy::Type::Global) || regions.any(|listed| listed == region || listed == "global")
}

pub fn price(sku: &Sku) -> Result<Price, ProviderError> {
    let product = format!("{} ({})", sku.description, sku.sku_id);
    let read_rate = || {
        let pricing = sku.pricing_info.last()?.pricing_expression.as_ref()?;
        let tiers = pricing.tiered_rates.iter().map(|tier| {
            let money = tier.unit_price.as_ref()?;
            Some((Decimal::from_f64(tier.start_usage_amount)?, Decimal::from(money.units) + Decimal::new(money.nanos.into(), 9), &money.currency_code))
        });
        let tiers = tiers.collect::<Option<Vec<_>>>()?;
        let (_, amount, currency) = *tiers.last()?;
        let has_flat_rate = tiers.is_sorted_by(|(left, ..), (right, ..)| left < right)
            && tiers.iter().all(|(_, _, code)| *code == currency)
            && tiers.iter().skip_while(|(_, rate, _)| rate.is_zero()).all(|(_, rate, _)| *rate == amount);
        Some(((amount, currency.clone()), &pricing.usage_unit, if has_flat_rate { "" } else { ", with other rates for other amounts" }))
    };
    let (rate, unit, limits) = read_rate().ok_or_else(|| {
        ProviderError::sdk(Provider::Google, "read a price")(format!("{product}: Cloud Billing lists no rate for it, or one without an amount. Look it up at https://cloud.google.com/skus"))
    })?;
    Price::from_rate(Provider::Google, product, rate, unit, limits)
}
