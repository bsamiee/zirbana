use core::iter;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{Provider, ProviderError, digitalocean::Client, http::pages};

use super::{Charge, Measure, Period, Price, PriceList, Product, Query};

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
    prices: Vec<Rate>,
}

#[derive(Deserialize)]
struct Attribute {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Rate {
    currency: String,
    #[serde(rename = "rate")]
    amount: Decimal,
    unit: String,
    monthly_cap: Option<Decimal>,
    #[serde(rename = "price_attributes", default)]
    conditions: Vec<Attribute>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Client {
    async fn products(&self, query: Query<'_>, _: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
        let read = async || {
            let skus = pages(Provider::Digitalocean, String::new(), move |token| page(self, query.service, token)).try_collect::<Vec<_>>().await?;
            Ok::<_, ProviderError>(skus.into_iter().map(product).filter(|product| query.selects(product)).collect())
        };
        self.cache.get(&format!("{query:?}"), read).await
    }
}

async fn page(client: &Client, group: &str, token: String) -> Result<(Vec<Sku>, Result<Option<String>, ProviderError>), ProviderError> {
    let parameters = iter::once(("page_size", "100")).chain((!token.is_empty()).then_some(("page_token", token.as_str()))).collect::<Vec<_>>();
    let page = client.get::<Page>(["catalog", "product-groups", group, "skus"], &parameters).await?;
    Ok((page.skus, Ok(page.next_page_token.filter(|next| !next.is_empty()))))
}

fn product(Sku { id, display_name, attributes, prices }: Sku) -> Product {
    let rates = prices.into_iter().flat_map(|Rate { currency, amount, unit, monthly_cap, conditions }| {
        let limits = conditions.iter().format_with("", |limit, write| write(&format_args!(", {} {}", limit.name, limit.value))).to_string();
        let usage = Price::from_rate(Provider::Digitalocean, Measure::Gigabyte, id.clone(), (amount, currency), &unit, &limits);
        let cap = usage.as_ref().ok().zip(monthly_cap.filter(|cap| *cap > Decimal::ZERO)).map(|(usage, cap)| Price { amount: cap, charge: Charge::Cap, period: Period::Month, ..usage.clone() });
        iter::once(usage).chain(cap.map(Ok))
    });
    let rates = rates.collect();
    let name = display_name.map(|name| ("display_name".to_owned(), name));
    Product { attributes: attributes.into_iter().map(|attribute| (attribute.name, attribute.value)).chain(name).collect(), regions: None, rates }
}
