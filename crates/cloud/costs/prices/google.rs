use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{Sku, geo_taxonomy, pricing_expression::TierRate};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use rust_decimal::{Decimal, prelude::FromPrimitive};
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Cache, ProviderError};

use super::{Charge, Estimate, Measure, Price, PriceList, Product, Query, Tier, lists::day};
use crate::{Gap, rates::Rate};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Meters(HashMap<String, Vec<Product>>);

impl Meters {
    pub async fn read(client: &Client, service: &str, region: &str, at: Timestamp) -> Result<Arc<Self>, ProviderError> {
        let read = async || {
            let products = client.products(Query { service, terms: &[("usageType", "OnDemand")], .. }, at).await?;
            let sold = products.iter().filter(|product| product.is_sold_in(region));
            Ok::<_, ProviderError>(Arc::new(Self(sold.filter_map(|product| Some((subject(product.attribute("description")?), product.clone()))).into_group_map())))
        };
        client.cache.get(&format!("{service}/{region} on {}", day(at)), read).await
    }

    pub fn subjects(&self) -> impl Iterator<Item = &str> { self.0.keys().map(String::as_str) }

    pub fn estimate(&self, meter: &str) -> Estimate { Estimate::of(meter, self.0.get(&subject(meter)).into_iter().flatten()) }

    pub fn hourly(&self, name: &str, parts: &[(String, Decimal)]) -> Estimate {
        let rates = parts.iter().map(|(meter, quantity)| {
            let used = |price: Price| match price.charge {
                Charge::Usage { rate, measure } => Price { charge: rate.times(quantity / measure.map_or(Decimal::ONE, |measure| measure.bytes().into())).into(), ..price },
                Charge::Prepaid { .. } | Charge::Metered { .. } => price,
            };
            self.estimate(meter).each(used).rate()
        });
        match Rate::sum(rates) {
            Ok(rate) => Price { product: format!("{name} ({})", parts.iter().map(|(meter, _)| meter).format(", ")), charge: rate.rounded().into() }.into(),
            Err(reason) => Gap::Omitted(format!("{name}: {reason}")).into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Client {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let catalog = self.open(CloudCatalog::builder()).await?;
        let skus = items(catalog.list_skus().set_parent(format!("services/{}", query.service)).by_item()).try_collect::<Vec<_>>().await?;
        Ok(skus.iter().map(Product::from).filter(|product| query.selects(product)).collect())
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
        let tiers = pricing.and_then(|pricing| pricing.tiered_rates.iter().map(|rate| tier(rate, &pricing.usage_unit)).collect::<Option<Vec<_>>>());
        Self {
            attributes: attributes.collect(),
            regions: (!is_global).then_some(regions),
            price: Price::listed(format!("{} ({})", sku.description, sku.sku_id), Measure::Gigabyte, tiers.unwrap_or_default()),
        }
    }
}

fn tier(rate: &TierRate, unit: &str) -> Option<Tier> {
    let money = rate.unit_price.as_ref()?;
    Some(Tier {
        from: Decimal::from_f64(rate.start_usage_amount)?,
        amount: Decimal::from(money.units) + Decimal::new(money.nanos.into(), 9),
        currency: money.currency_code.clone(),
        unit: unit.to_owned(),
        monthly_cap: None,
    })
}

fn subject(description: &str) -> String {
    let name = description.split_once(" in ").map_or(description, |(name, _)| name).to_ascii_lowercase();
    let words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).map(|word| word.trim_end_matches("instance"));
    words.filter(|word| !matches!(*word, "amd" | "arm" | "gpu" | "nvidia" | "running" | "tesla")).map(|word| if word == "plus" { "mega" } else { word }).collect()
}
