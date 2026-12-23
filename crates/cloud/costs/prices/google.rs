use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{PricingInfo, geo_taxonomy};
use google_cloud_gax::paginator::ItemPaginator;
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Price, Sku, Tier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Skus {
    pub client: Client,
}

impl Skus {
    pub async fn list(&self, service: &str, region: Option<&str>, currency: &str) -> Result<Vec<Sku>, ProviderError> {
        let catalog = self.client.open(async |credentials| CloudCatalog::builder().with_credentials(credentials).build().await).await?;
        catalog
            .list_skus()
            .set_parent(if service.starts_with("services/") { service.to_owned() } else { format!("services/{service}") })
            .set_currency_code(currency)
            .by_item()
            .into_stream()
            .map_err(ProviderError::sdk(Provider::Google, "read the Cloud Billing catalog"))
            .try_filter_map(async |sku| {
                let regional = region.is_none_or(|region| {
                    sku.service_regions.iter().any(|id| id == region || id == "global")
                        || sku.geo_taxonomy.as_ref().is_some_and(|geo| matches!(geo.r#type, geo_taxonomy::Type::Global) || geo.regions.iter().any(|id| id == region))
                });
                regional.then(|| decode(sku)).transpose()
            })
            .try_collect()
            .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode(sku: google_cloud_billing_v1::model::Sku) -> Result<Sku, ProviderError> {
    let populated = |label: String| (!label.is_empty()).then_some(label);
    let (family, group, usage) = sku.category.map_or_default(|category| (populated(category.resource_family), populated(category.resource_group), populated(category.usage_type)));
    let prices = sku.pricing_info.into_iter().map(price).collect::<Result<_, _>>()?;
    let regions = (!sku.service_regions.is_empty()).then_some(sku.service_regions).or_else(|| sku.geo_taxonomy.map(|geo| geo.regions)).unwrap_or_default();
    Ok(Sku { name: sku.name, id: sku.sku_id, description: sku.description, family, group, usage, regions, prices })
}

fn price(item: PricingInfo) -> Result<Price, ProviderError> {
    let invalid = |reason: String| ProviderError::sdk(Provider::Google, "decode the Cloud Billing price")(reason);
    let missing = |field: &str| invalid(format!("the provider omitted {field}"));
    let time = item.effective_time.ok_or_else(|| missing("the effective time"))?;
    let effective = Timestamp::new(time.seconds(), time.nanos()).map_err(|error| invalid(error.to_string()))?;
    let expression = item.pricing_expression.ok_or_else(|| missing("the pricing expression"))?;
    let tiers = expression
        .tiered_rates
        .into_iter()
        .map(|tier| {
            let money = tier.unit_price.ok_or_else(|| missing("a tier amount"))?;
            let valid_nanos = (-999_999_999..=999_999_999).contains(&money.nanos) && (money.units == 0 || money.nanos == 0 || (money.units > 0) == (money.nanos > 0));
            let unit_price = valid_nanos
                .then(|| Decimal::from(money.units).checked_add(Decimal::new(i64::from(money.nanos), 9)))
                .flatten()
                .ok_or_else(|| invalid("the provider returned an invalid tier amount".to_owned()))?;
            let usage_start = Decimal::from_f64(tier.start_usage_amount).ok_or_else(|| invalid("the provider returned a non-finite tier boundary".to_owned()))?;
            Ok(Tier { usage_start, unit_price, currency: money.currency_code })
        })
        .collect::<Result<_, ProviderError>>()?;
    Ok(Price {
        effective,
        unit: expression.usage_unit,
        base_unit: expression.base_unit,
        base_units_per_unit: Decimal::from_f64(expression.base_unit_conversion_factor).filter(|factor| *factor > Decimal::ZERO),
        tiers,
    })
}
