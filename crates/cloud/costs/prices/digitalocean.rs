use core::future::ready;

use async_trait::async_trait;
use futures::TryStreamExt;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Cache, ProviderError, digitalocean::Team};

use super::{Measure, PriceList, Product, Query, Tier, UnitPrice};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Sku {
    #[serde(rename = "sku")]
    id: String,
    display_name: Option<String>,
    #[serde(default)]
    attributes: Vec<Attribute>,
    prices: Vec<Listed>,
}

impl From<Sku> for Product {
    fn from(Sku { id, display_name, attributes, prices }: Sku) -> Self {
        let rows = prices.iter().map(|price| Some((price.tier()?, price.currency.as_str(), price.unit.as_str()))).collect::<Option<Vec<_>>>();
        let display_name = display_name.map(|name| ("display_name".to_owned(), name));
        let attributes = attributes.into_iter().map(|Attribute { name, value }| (name, value)).chain(display_name);
        Self { name: id, attributes: attributes.collect(), unit_price: rows.and_then(|rows| UnitPrice::listed(Measure::Gigabyte, rows)), .. }
    }
}

#[derive(Deserialize)]
struct Attribute {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Listed {
    currency: String,
    rate: Decimal,
    unit: String,
    monthly_cap: Option<Decimal>,
    #[serde(rename = "price_attributes", default)]
    conditions: Vec<Attribute>,
}

impl Listed {
    fn tier(&self) -> Option<Tier> {
        let from = self.conditions.iter().try_fold(Decimal::ZERO, |from, Attribute { name, value }| match name.as_str() {
            "min" => value.parse().ok(),
            "max" => Some(from),
            _ => None,
        })?;
        Some(Tier { from, amount: self.rate, monthly_cap: self.monthly_cap.filter(|cap| !cap.is_zero()) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Team {
    fn cache(&self) -> &Cache { &self.client.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let skus = self.client.rows::<Sku>(["catalog", "product-groups", query.service, "skus"], [("page_size", "100")]);
        skus.map_ok(Product::from).try_filter(|product| ready(query.selects(product))).try_collect().await
    }
}
