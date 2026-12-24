use core::iter;

use futures::{StreamExt, TryStreamExt, stream};
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Charge, Listing, Measure, Period, Price, Product};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Page {
    skus: Vec<Listed>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct Listed {
    sku: String,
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
}

impl From<Listed> for Product {
    fn from(Listed { sku, attributes, prices }: Listed) -> Self {
        let quoted = prices.into_iter().filter_map(|Rate { currency, amount, unit, monthly_cap }| {
            let (measure, period) = match unit.as_str() {
                "ITEM_PER_SECOND" => (Measure::Item, Period::Second),
                "ITEM_PER_HOUR" => (Measure::Item, Period::Hour),
                "GIB_PER_HOUR" => (Measure::Gibibyte, Period::Hour),
                _ => return None,
            };
            let usage = Price { product: sku.clone(), currency, amount, measure, period, .. };
            let cap = monthly_cap.filter(|cap| *cap > Decimal::ZERO).map(|cap| Price { amount: cap, charge: Charge::Cap, period: Period::Month, ..usage.clone() });
            Some(iter::once(usage).chain(cap))
        });
        Self { attributes: attributes.into_iter().map(|attribute| (attribute.name, attribute.value)).collect(), prices: quoted.flatten().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn skus(client: &Client, groups: &[&str]) -> Listing {
    let listed = stream::iter(groups.iter().copied()).flat_map(|group| pages(Provider::Digitalocean, None, move |token| page(client, group, token)));
    gather(listed.map_ok(|skus| stream::iter(skus).map(Product::from).map(Ok)).try_flatten().boxed()).await.into()
}

async fn page(client: &Client, group: &str, token: Option<String>) -> Result<(Vec<Listed>, Result<Option<Option<String>>, ProviderError>), ProviderError> {
    let query = iter::once(("page_size", "100")).chain(token.as_deref().map(|token| ("page_token", token))).collect::<Vec<_>>();
    let page = client.get::<Page>(["catalog", "product-groups", group, "skus"], &query).await?;
    Ok((page.skus, Ok(page.next_page_token.filter(|next| !next.is_empty()).map(Some))))
}
