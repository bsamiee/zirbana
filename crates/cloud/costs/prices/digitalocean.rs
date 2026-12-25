use core::iter;

use futures::StreamExt;
use futures::future::join_all;
use itertools::Itertools;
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
    #[serde(rename = "price_attributes", default)]
    conditions: Vec<Attribute>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn skus(client: &Client, groups: &[&str]) -> Listing {
    let reads = groups.iter().copied().map(|group| gather(pages(Provider::Digitalocean, None, move |token| page(client, group, token)).boxed()));
    let (rows, failures): (Vec<_>, Vec<_>) = join_all(reads).await.into_iter().unzip();
    let products = rows.into_iter().flatten().flatten().unique_by(|listed| listed.sku.clone()).map(product);
    Listing { products: products.collect(), failure: failures.into_iter().flatten().next() }
}

async fn page(client: &Client, group: &str, token: Option<String>) -> Result<(Vec<Listed>, Result<Option<Option<String>>, ProviderError>), ProviderError> {
    let query = iter::once(("page_size", "100")).chain(token.as_deref().map(|token| ("page_token", token))).collect::<Vec<_>>();
    let page = client.get::<Page>(["catalog", "product-groups", group, "skus"], &query).await?;
    Ok((page.skus, Ok(page.next_page_token.filter(|next| !next.is_empty()).map(Some))))
}

fn product(Listed { sku, attributes, prices }: Listed) -> Product {
    let rates = prices.into_iter().flat_map(|Rate { currency, amount, unit, monthly_cap, conditions }| {
        let limits = conditions.iter().format_with("", |limit, write| write(&format_args!(", {} {}", limit.name, limit.value)));
        let usage = Price::read(Provider::Digitalocean, sku.clone(), currency, amount, measured(&unit).filter(|_| conditions.is_empty()), format_args!("{unit}{limits}"));
        let cap = usage.as_ref().ok().zip(monthly_cap.filter(|cap| *cap > Decimal::ZERO)).map(|(usage, cap)| Price { amount: cap, charge: Charge::Cap, period: Period::Month, ..usage.clone() });
        iter::once(usage).chain(cap.map(Ok))
    });
    Product { attributes: attributes.into_iter().map(|attribute| (attribute.name, attribute.value)).collect(), rates: rates.collect() }
}

fn measured(unit: &str) -> Option<(Measure, Period)> {
    match unit {
        "ITEM_PER_SECOND" => Some((Measure::Item, Period::Second)),
        "ITEM_PER_HOUR" => Some((Measure::Item, Period::Hour)),
        "GIB_PER_SECOND" => Some((Measure::Gibibyte, Period::Second)),
        "GIB_PER_HOUR" => Some((Measure::Gibibyte, Period::Hour)),
        "GB_PER_SECOND" => Some((Measure::Gigabyte, Period::Second)),
        "GB_PER_HOUR" => Some((Measure::Gigabyte, Period::Hour)),
        _ => None,
    }
}
