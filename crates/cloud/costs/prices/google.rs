use core::future::ready;

use futures::{Stream, TryStreamExt};
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{PricingInfo, geo_taxonomy};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::Serialize;
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Provider, ProviderError};

// --- [VALUES] --------------------------------------------------------------------------

const GLOBAL: &str = "global";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sku {
    pub name: String,
    pub id: String,
    pub description: String,
    pub family: Option<String>,
    pub group: Option<String>,
    pub usage: Option<String>,
    pub regions: Vec<String>,
    pub rates: Vec<Rate>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rate {
    pub effective: Timestamp,
    pub unit: String,
    pub base_unit: String,
    pub base_units_per_unit: Option<Decimal>,
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tier {
    pub usage_start: Decimal,
    pub unit_price: Decimal,
    pub currency: String,
}

#[derive(Debug)]
pub struct CatalogEntry {
    pub sku: Sku,
    pub price_error: Option<Box<ProviderError>>,
}

impl CatalogEntry {
    #[must_use]
    pub fn covers(&self, region: &str) -> bool { self.sku.regions.iter().any(|id| id == region || id == GLOBAL) }
}

#[derive(Debug, Clone)]
pub struct Skus {
    pub client: Client,
}

impl Skus {
    pub async fn list(&self, service: &str, region: Option<&str>, currency: &str) -> Result<Vec<Sku>, ProviderError> {
        self.entries(service, region, currency).await?.and_then(|entry| ready(entry.price_error.map_or(Ok(entry.sku), |error| Err(*error)))).try_collect().await
    }

    pub async fn entries<'region>(
        &self,
        service: &str,
        region: Option<&'region str>,
        currency: &str,
    ) -> Result<impl Stream<Item = Result<CatalogEntry, ProviderError>> + Send + use<'region>, ProviderError> {
        let catalog = self.client.open(CloudCatalog::builder()).await?;
        let parent = if service.starts_with("services/") { service.to_owned() } else { format!("services/{service}") };
        Ok(items(catalog.list_skus().set_parent(parent).set_currency_code(currency).by_item())
            .map_err(ProviderError::sdk(Provider::Google, "read the Cloud Billing catalog"))
            .map_ok(decode)
            .try_filter(move |entry| ready(region.is_none_or(|region| entry.covers(region)))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode(sku: google_cloud_billing_v1::model::Sku) -> CatalogEntry {
    let populated = |label: String| (!label.is_empty()).then_some(label);
    let (family, group, usage) = sku.category.map_or_default(|category| (populated(category.resource_family), populated(category.resource_group), populated(category.usage_type)));
    let regions = match sku.geo_taxonomy {
        Some(geo) if matches!(geo.r#type, geo_taxonomy::Type::Global) => vec![GLOBAL.to_owned()],
        Some(geo) => sku.service_regions.into_iter().chain(geo.regions).unique().collect(),
        None => sku.service_regions,
    };
    let rates = sku.pricing_info.into_iter().map(|item| rate(item, &sku.description, &sku.sku_id)).collect::<Result<_, _>>();
    let (rates, price_error) = match rates {
        Ok(rates) => (rates, None),
        Err(error) => (Vec::new(), Some(Box::new(error))),
    };
    CatalogEntry { sku: Sku { name: sku.name, id: sku.sku_id, description: sku.description, family, group, usage, regions, rates }, price_error }
}

fn rate(item: PricingInfo, description: &str, id: &str) -> Result<Rate, ProviderError> {
    let invalid = |reason: &str| ProviderError::sdk(Provider::Google, "decode the Cloud Billing price")(format!("{description} ({id}): {reason}"));
    let time = item.effective_time.ok_or_else(|| invalid("missing effective time"))?;
    let effective = Timestamp::new(time.seconds(), time.nanos()).map_err(|error| invalid(&error.to_string()))?;
    let expression = item.pricing_expression.ok_or_else(|| invalid("missing pricing expression"))?;
    let tiers = expression
        .tiered_rates
        .into_iter()
        .map(|tier| {
            let money = tier.unit_price.ok_or_else(|| invalid("missing tier amount"))?;
            let valid_nanos = (-999_999_999..=999_999_999).contains(&money.nanos) && (money.units == 0 || money.nanos == 0 || (money.units > 0) == (money.nanos > 0));
            let unit_price = valid_nanos.then(|| Decimal::from(money.units).checked_add(Decimal::new(i64::from(money.nanos), 9))).flatten().ok_or_else(|| invalid("invalid tier amount"))?;
            let usage_start = Decimal::from_f64(tier.start_usage_amount).ok_or_else(|| invalid("invalid tier boundary"))?;
            Ok(Tier { usage_start, unit_price, currency: money.currency_code })
        })
        .collect::<Result<_, ProviderError>>()?;
    Ok(Rate {
        effective,
        unit: expression.usage_unit,
        base_unit: expression.base_unit,
        base_units_per_unit: Decimal::from_f64(expression.base_unit_conversion_factor).filter(|factor| *factor > Decimal::ZERO),
        tiers,
    })
}
