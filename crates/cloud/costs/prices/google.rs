use std::sync::Arc;

use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{Sku, geo_taxonomy};
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Provider, ProviderError};

use super::{Measure, Period, Price};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn skus(client: &Client, service: &str, currency: &str) -> Result<Arc<[Sku]>, ProviderError> {
    let read = async || {
        let catalog = client.open(CloudCatalog::builder()).await?;
        let listed = items(catalog.list_skus().set_parent(format!("services/{service}")).set_currency_code(currency).by_item());
        listed.try_collect::<Vec<_>>().await.map(Arc::from).map_err(ProviderError::sdk(Provider::Google, "read the Cloud Billing catalog"))
    };
    client.cached(&format!("{service}/{currency}"), read).await
}

#[must_use]
pub fn covers(sku: &Sku, region: &str) -> bool {
    let geography = sku.geo_taxonomy.as_ref();
    let mut regions = sku.service_regions.iter().chain(geography.into_iter().flat_map(|geography| &geography.regions));
    geography.is_some_and(|geography| geography.r#type == geo_taxonomy::Type::Global) || regions.any(|listed| listed == region || listed == "global")
}

pub fn price(sku: &Sku) -> Result<Price, ProviderError> {
    let product = format!("{} ({})", sku.description, sku.sku_id);
    let unknown = |reason: &str| ProviderError::sdk(Provider::Google, "read a Cloud Billing price")(format!("{product}: {reason}"));
    let pricing = sku.pricing_info.last().and_then(|info| info.pricing_expression.as_ref()).ok_or_else(|| unknown("missing price"))?;
    let (measure, period) = pricing.usage_unit.rsplit_once('.').unwrap_or(("", &pricing.usage_unit));
    let measure = match measure {
        "" => Measure::Item,
        "GiBy" => Measure::Gibibyte,
        "GBy" => Measure::Gigabyte,
        _ => return Err(unknown("unknown unit")),
    };
    let period = match period {
        "s" => Period::Second,
        "h" => Period::Hour,
        "d" => Period::Day,
        "mo" => Period::Month,
        _ => return Err(unknown("unknown period")),
    };
    let tiers = pricing.tiered_rates.iter().map(|tier| {
        let money = tier.unit_price.as_ref()?;
        Some((Decimal::from_f64(tier.start_usage_amount)?, Decimal::from(money.units) + Decimal::new(money.nanos.into(), 9), &money.currency_code))
    });
    let tiers = tiers.collect::<Option<Vec<_>>>().ok_or_else(|| unknown("missing tier amount"))?;
    let (_, amount, currency) = *tiers.last().ok_or_else(|| unknown("missing rates"))?;
    let is_flat = tiers.is_sorted_by(|(left, ..), (right, ..)| left < right) && tiers.iter().skip_while(|(_, rate, _)| rate.is_zero()).all(|(_, rate, _)| *rate == amount);
    is_flat.ok_or_else(|| unknown("usage tiers have no single public rate"))?;
    Ok(Price { product, currency: currency.clone(), amount, measure, period, .. })
}
