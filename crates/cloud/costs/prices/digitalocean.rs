use core::iter;

use async_trait::async_trait;
use futures::TryStreamExt;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Cache, Provider, ProviderError, digitalocean::Client, http::pages};

use super::{Measure, Price, PriceList, Product, Query, Tier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Page {
    skus: Vec<Sku>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct Sku {
    #[serde(rename = "sku")]
    id: String,
    display_name: Option<String>,
    #[serde(default)]
    attributes: Vec<Attribute>,
    prices: Vec<Listed>,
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
    fn tier(self) -> Option<Tier> {
        let from = self.conditions.iter().try_fold(Decimal::ZERO, |from, Attribute { name, value }| match name.as_str() {
            "min" => value.parse().ok(),
            "max" => Some(from),
            _ => None,
        })?;
        Some(Tier { from, amount: self.rate, currency: self.currency, unit: self.unit, monthly_cap: self.monthly_cap.filter(|cap| !cap.is_zero()) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Client {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let skus = pages(Provider::Digitalocean, String::new(), async |token: String| {
            let parameters = iter::once(("page_size", "100")).chain((!token.is_empty()).then_some(("page_token", token.as_str()))).collect::<Vec<_>>();
            let page = self.get::<Page>(["catalog", "product-groups", query.service, "skus"], &parameters).await?;
            Ok((page.skus, Ok(page.next_page_token.filter(|next| !next.is_empty()))))
        });
        let skus = skus.try_collect::<Vec<_>>().await?;
        Ok(skus.into_iter().map(Product::from).filter(|product| query.selects(product)).collect())
    }
}

impl From<Sku> for Product {
    fn from(Sku { id, display_name, attributes, prices }: Sku) -> Self {
        let tiers = prices.into_iter().map(Listed::tier).collect::<Option<Vec<_>>>();
        let name = display_name.map(|name| ("display_name".to_owned(), name));
        let attributes = attributes.into_iter().map(|Attribute { name, value }| (name, value)).chain(name);
        Self { attributes: attributes.collect(), regions: None, price: Price::listed(id, Measure::Gigabyte, tiers.unwrap_or_default()) }
    }
}
