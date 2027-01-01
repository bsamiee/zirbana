use core::future::ready;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{Sku, geo_taxonomy};
use jiff::{Timestamp, civil::Date};
use rust_decimal::{Decimal, prelude::FromPrimitive};
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Cache, ProviderError};

use super::{Measure, Meters, PriceList, Product, Query, Tier, UnitPrice, lists::day};

// --- [VALUES] --------------------------------------------------------------------------

pub const COMPUTE_ENGINE: &str = "6F81-5844-456A";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Meters {
    pub async fn google(client: &Client, service: &str, region: &str, at: Timestamp) -> Result<Arc<Self>, ProviderError> {
        let index = async || {
            let products = client.products(Query { service, terms: &[("usageType", "OnDemand")], .. }, at).await?;
            Ok(Arc::new(Self::by(products, |product| product.attribute("description").filter(|_| product.is_sold_in(region)), subject)))
        };
        client.cache.get(&format!("{service}/{region} on {}", day(at)), index).await
    }
}

#[async_trait]
impl PriceList for Client {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let catalog = self.open(CloudCatalog::builder()).await?;
        let skus = items(catalog.list_skus().set_parent(format!("services/{}", query.service)).by_item());
        skus.map_ok(|sku| Product::from(&sku)).try_filter(|product| ready(query.selects(product))).try_collect().await
    }
}

impl From<&Sku> for Product {
    fn from(sku: &Sku) -> Self {
        let geography = sku.geo_taxonomy.as_ref();
        let regions = sku.service_regions.iter().chain(geography.into_iter().flat_map(|geography| &geography.regions)).cloned().collect::<BTreeSet<_>>();
        let is_global = geography.is_some_and(|geography| geography.r#type == geo_taxonomy::Type::Global) || regions.contains("global");
        let category = sku.category.iter().flat_map(|category| [("resourceFamily", &category.resource_family), ("resourceGroup", &category.resource_group), ("usageType", &category.usage_type)]);
        let attributes = category.chain([("description", &sku.description)]).map(|(name, value)| (name.to_owned(), value.clone()));
        let pricing = sku.pricing_info.last().and_then(|info| info.pricing_expression.as_ref());
        let unit_price = pricing.and_then(|pricing| {
            let rows = pricing.tiered_rates.iter().map(|rate| {
                let money = rate.unit_price.as_ref()?;
                let tier = Tier { from: Decimal::from_f64(rate.start_usage_amount)?, amount: Decimal::from(money.units) + Decimal::new(money.nanos.into(), 9), .. };
                Some((tier, money.currency_code.as_str(), pricing.usage_unit.as_str()))
            });
            UnitPrice::listed(Measure::Gigabyte, rows.collect::<Option<Vec<_>>>()?)
        });
        Self { name: format!("{} ({})", sku.description, sku.sku_id), attributes: attributes.collect(), regions: (!is_global).then_some(regions), unit_price }
    }
}

fn subject(description: &str) -> String {
    let name = description.split_once(" in ").map_or(description, |(name, _)| name).to_ascii_lowercase();
    let words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).map(|word| word.trim_end_matches("instance"));
    words.filter(|word| !matches!(*word, "amd" | "arm" | "gpu" | "nvidia" | "running" | "tesla")).map(|word| if word == "plus" { "mega" } else { word }).collect()
}
