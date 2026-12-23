use core::ops::Range;

use futures::TryStreamExt;
use google_cloud_billing_v1::model::{PricingInfo, Sku, geo_taxonomy};
use google_cloud_gax::paginator::ItemPaginator;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::Serialize;
use zirbana::names::VariableName;

use super::{Bill, Usage};
use crate::account::{Accounts, Provider};
use crate::errors::{VendorsError, sdk};
use crate::google::Session;

// --- [CATALOG] -------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub name: String,
    pub id: String,
    pub description: String,
    pub family: Option<String>,
    pub group: Option<String>,
    pub usage: Option<String>,
    pub regions: Vec<String>,
    pub prices: Vec<Price>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub effective: Timestamp,
    pub unit: String,
    pub base_unit: String,
    pub base_units_per_unit: Option<Decimal>,
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tier {
    pub usage_at: Decimal,
    pub unit_price: Decimal,
    pub currency: String,
}

#[derive(Debug)]
pub struct CatalogQuery<'catalog> {
    pub service: &'catalog str,
    pub region: Option<&'catalog str>,
    pub currency: &'catalog str,
    pub credential: Option<&'catalog VariableName>,
}

pub async fn google_catalog(query: &CatalogQuery<'_>, accounts: &Accounts) -> Result<Vec<CatalogEntry>, VendorsError> {
    let session = accounts.scope(query.credential).google(query.service).await?;
    let client = session.billing_catalog().await?;
    let parent = query.service.strip_prefix("services/").map_or_else(|| format!("services/{}", query.service), |_| query.service.to_owned());
    client
        .list_skus()
        .set_parent(parent)
        .set_currency_code(query.currency)
        .by_item()
        .into_stream()
        .map_err(sdk(Provider::Google, "read the Cloud Billing catalog"))
        .try_filter_map(async |sku| {
            let regional = query.region.is_none_or(|region| {
                sku.service_regions.iter().any(|id| id == region || id == "global")
                    || sku.geo_taxonomy.as_ref().is_some_and(|geo| matches!(geo.r#type, geo_taxonomy::Type::Global) || geo.regions.iter().any(|id| id == region))
            });
            regional.then(|| entry(sku)).transpose()
        })
        .try_collect()
        .await
}

fn entry(sku: Sku) -> Result<CatalogEntry, VendorsError> {
    let populated = |label: String| (!label.is_empty()).then_some(label);
    let (family, group, usage) = sku.category.map_or_default(|category| (populated(category.resource_family), populated(category.resource_group), populated(category.usage_type)));
    let prices = sku.pricing_info.into_iter().map(price).collect::<Result<_, _>>()?;
    let regions = (!sku.service_regions.is_empty()).then_some(sku.service_regions).or_else(|| sku.geo_taxonomy.map(|geo| geo.regions)).unwrap_or_default();
    Ok(CatalogEntry { name: sku.name, id: sku.sku_id, description: sku.description, family, group, usage, regions, prices })
}

fn price(item: PricingInfo) -> Result<Price, VendorsError> {
    let missing = |field| sdk(Provider::Google, "decode the Cloud Billing price")(format!("the provider omitted {field}"));
    let time = item.effective_time.ok_or_else(|| missing("the effective time"))?;
    let effective = Timestamp::new(time.seconds(), time.nanos()).map_err(sdk(Provider::Google, "decode the Cloud Billing price date"))?;
    let expression = item.pricing_expression.ok_or_else(|| missing("the pricing expression"))?;
    let tiers = expression
        .tiered_rates
        .into_iter()
        .map(|tier| {
            let price = tier.unit_price.ok_or_else(|| missing("a tier amount"))?;
            let valid_nanos = (-999_999_999..=999_999_999).contains(&price.nanos) && (price.units == 0 || price.nanos == 0 || (price.units > 0) == (price.nanos > 0));
            let unit_price = valid_nanos
                .then(|| Decimal::from(price.units).checked_add(Decimal::new(i64::from(price.nanos), 9)))
                .flatten()
                .ok_or_else(|| sdk(Provider::Google, "decode the Cloud Billing price")("the provider returned an invalid tier amount"))?;
            let usage_at = Decimal::from_f64(tier.start_usage_amount).ok_or_else(|| sdk(Provider::Google, "decode the Cloud Billing price")("the provider returned a non-finite tier boundary"))?;
            Ok(Tier { usage_at, unit_price, currency: price.currency_code })
        })
        .collect::<Result<_, VendorsError>>()?;
    Ok(Price {
        effective,
        unit: expression.usage_unit,
        base_unit: expression.base_unit,
        base_units_per_unit: Decimal::from_f64(expression.base_unit_conversion_factor).filter(|factor| *factor > Decimal::ZERO),
        tiers,
    })
}

// --- [PROJECT BILLING] -----------------------------------------------------------------

pub(super) async fn observe(session: &Session, project: &str, dates: Range<Date>) -> Result<Bill, VendorsError> {
    let name = format!("projects/{project}");
    let info = session.cloud_billing().await?.get_project_billing_info().set_name(name).send().await.map_err(sdk(Provider::Google, "read the project's billing relationship"))?;
    let account = (!info.billing_account_name.is_empty()).then_some(info.billing_account_name);
    let enabled = info.billing_enabled;
    let usage =
        Usage::new(dates, (Vec::new(), (enabled || account.is_some()).then(|| "Google Cloud charge rows require the project's configured BigQuery billing export".to_owned()).into_iter().collect()));
    Ok(Bill::Google { project: info.project_id, account, enabled, usage })
}
