use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_billing_v1::client::CloudCatalog;
use google_cloud_billing_v1::model::{Sku, geo_taxonomy};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::{Decimal, prelude::FromPrimitive};
use zirbana_accounts::google::{Client, items};
use zirbana_accounts::{Provider, ProviderError};

use super::{Estimate, Measure, Period, Price, PriceList, Product, Query};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Meters {
    products: Arc<[Product]>,
    region: String,
    subjects: HashMap<String, Vec<usize>>,
}

impl Meters {
    pub async fn read(client: &Client, service: &str, region: &str, at: Timestamp) -> Result<Arc<Self>, ProviderError> {
        let read = async || {
            let products = client.products(Query { service, terms: &[("usageType", "OnDemand")], .. }, at).await?;
            let subjects = products.iter().enumerate().filter_map(|(index, product)| Some((subject(product.attribute("description")?), index))).into_group_map();
            Ok::<_, ProviderError>(Arc::new(Self { products, region: region.to_owned(), subjects }))
        };
        client.cache.get(&format!("{service}/{region}"), read).await
    }

    pub fn subjects(&self) -> impl Iterator<Item = &str> { self.subjects.keys().map(String::as_str) }

    pub fn products(&self, name: &str) -> impl Iterator<Item = &Product> {
        let products = self.subjects.get(&subject(name)).into_iter().flatten().filter_map(|index| self.products.get(*index));
        products.filter(|product| product.is_sold_in(&self.region))
    }

    #[must_use]
    pub fn hourly(&self, name: &str, parts: &[(String, Decimal)]) -> Estimate {
        let costs = parts.iter().map(|(part, quantity)| self.cost(part, *quantity).map_err(|reason| format!("{name}: {reason}"))).collect::<Result<Vec<_>, _>>();
        let total = costs.and_then(|costs| {
            let (amounts, currencies): (Vec<_>, BTreeSet<_>) = costs.into_iter().unzip();
            let currency = currencies.into_iter().exactly_one().map_err(|_| format!("the price list names no single currency for the parts of {name}"))?;
            Ok(Price { product: format!("{name} ({})", parts.iter().map(|(part, _)| part).format(", ")), currency, amount: amounts.into_iter().sum(), period: Period::Hour, .. })
        });
        total.map_or_else(|reason| Estimate::default().warn([reason]), |price| Estimate { prices: vec![price], ..Estimate::default() })
    }

    fn cost(&self, part: &str, quantity: Decimal) -> Result<(Decimal, String), String> {
        let estimate = Estimate::of(part, self.products(part));
        let ([price], []) = (estimate.prices.as_slice(), estimate.warnings.as_slice()) else {
            return Err(format!("the price list has no single rate for {part}. {}", estimate.warnings.iter().format(", ")));
        };
        let hours = match price.period {
            Period::Hour => Some(1),
            Period::Month => Some(730),
            Period::Second | Period::Day | Period::Week | Period::Year | Period::Once => None,
        };
        let cost = hours.and_then(|hours| price.amount.checked_mul(quantity)?.checked_div(Decimal::from(price.measure.size()) * Decimal::from(hours)));
        cost.map(|cost| (cost, price.currency.clone())).ok_or_else(|| format!("no hourly cost follows from the unit of {price}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Client {
    async fn products(&self, query: Query<'_>, _: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let read = async || {
            let catalog = self.open(CloudCatalog::builder()).await?;
            let skus = items(catalog.list_skus().set_parent(format!("services/{}", query.service)).by_item());
            let skus = skus.try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(Provider::Google, "read the Cloud Billing catalog"))?;
            Ok::<_, ProviderError>(skus.iter().map(product).filter(|product| query.selects(product)).collect())
        };
        self.cache.get(&format!("{query:?}"), read).await
    }
}

#[must_use]
pub fn product(sku: &Sku) -> Product {
    let geography = sku.geo_taxonomy.as_ref();
    let regions = sku.service_regions.iter().chain(geography.into_iter().flat_map(|geography| &geography.regions)).cloned().collect::<BTreeSet<_>>();
    let is_global = geography.is_some_and(|geography| geography.r#type == geo_taxonomy::Type::Global) || regions.contains("global");
    let category = sku.category.iter().flat_map(|category| [("resourceFamily", &category.resource_family), ("resourceGroup", &category.resource_group), ("usageType", &category.usage_type)]);
    let attributes = category.chain([("description", &sku.description)]).map(|(name, value)| (name.to_owned(), value.clone()));
    Product { attributes: attributes.collect(), regions: (!is_global).then_some(regions), rates: vec![price(sku)] }
}

fn price(sku: &Sku) -> Result<Price, ProviderError> {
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
    Price::from_rate(Provider::Google, Measure::Gigabyte, product, rate, unit, limits)
}

fn subject(description: &str) -> String {
    let name = description.split_once(" in ").map_or(description, |(name, _)| name).to_ascii_lowercase();
    let words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).map(|word| word.trim_end_matches("instance"));
    words.filter(|word| !matches!(*word, "amd" | "arm" | "gpu" | "nvidia" | "running" | "tesla")).map(|word| if word == "plus" { "mega" } else { word }).collect()
}
