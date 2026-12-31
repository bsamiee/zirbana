use async_trait::async_trait;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use reqwest::Method;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::azure::{self, location_name};
use zirbana_accounts::{
    Cache, Provider, ProviderError,
    http::{self, pages},
};

use super::{Measure, Price, PriceList, Product, Query, Tier, lists::day};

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
    #[serde(rename = "armRegionName")]
    region: String,
    effective_start_date: Option<Timestamp>,
    currency_code: String,
    unit_of_measure: String,
    tier_minimum_units: Decimal,
    retail_price: Decimal,
}

impl Meter {
    fn identity(&self) -> [&str; 4] { [&self.sku_id, &self.id, &self.currency_code, &self.region] }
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for RetailPrices {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, on: Date) -> Result<Vec<Product>, ProviderError> {
        let equal = |field: &str, value: &str| format!("{field} eq '{}'", value.replace('\'', "''"));
        let region = query.region.map(|region| equal("tolower(armRegionName)", &location_name(region)));
        let terms = query.terms.iter().map(|(field, value)| equal(&format!("tolower({field})"), &value.to_ascii_lowercase()));
        let filter = [equal("serviceName", query.service), equal("priceType", "Consumption")].into_iter().chain(region).chain(terms).join(" and ");
        let mut first = self.api.url(["prices"])?;
        first.query_pairs_mut().extend_pairs([("api-version", "2023-01-01-preview"), ("meterRegion", "'primary'"), ("$filter", &filter)]);
        let meters = pages(Provider::Azure, String::from(first), async |link| {
            let Page { items, next_page_link } = self.api.send(self.api.to(Method::GET, &link)?).await?.decode()?;
            Ok((items, Ok(next_page_link.filter(|link| !link.is_empty()))))
        });
        let meters = meters.try_collect::<Vec<_>>().await?;
        let effective = meters.into_iter().filter(|meter| meter.effective_start_date.is_none_or(|start| day(start) <= on));
        let effective = effective.sorted_unstable_by(|left, right| (left.identity(), left.effective_start_date).cmp(&(right.identity(), right.effective_start_date))).collect_vec();
        let versions = effective.chunk_by(|left, right| left.identity() == right.identity());
        let current = versions.filter_map(|versions| versions.chunk_by(|left, right| left.effective_start_date == right.effective_start_date).next_back());
        Ok(current.filter_map(product).collect())
    }
}

#[async_trait]
impl PriceList for azure::Client {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, on: Date) -> Result<Vec<Product>, ProviderError> { RetailPrices::connect()?.read(query, on).await }
}

fn product(tiers: &[Meter]) -> Option<Product> {
    let Meter { product_name, sku_name, sku_id, name, id, arm_sku_name, region, .. } = tiers.first()?;
    let attributes = [("productName", product_name), ("skuName", sku_name), ("meterName", name), ("armSkuName", arm_sku_name)];
    let tiers = tiers.iter().map(|Meter { tier_minimum_units: from, retail_price: amount, currency_code, unit_of_measure, .. }| Tier {
        from: *from,
        amount: *amount,
        currency: currency_code.clone(),
        unit: unit_of_measure.clone(),
        monthly_cap: None,
    });
    Some(Product {
        attributes: attributes.map(|(name, value)| (name.to_owned(), value.clone())).into(),
        regions: (!matches!(region.as_str(), "" | "Global")).then(|| [region.clone()].into()),
        price: Price::listed(format!("{product_name} / {sku_name} / {name} ({sku_id}, meter {id})"), Measure::Gibibyte, tiers),
    })
}
