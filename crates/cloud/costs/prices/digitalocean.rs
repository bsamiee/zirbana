use std::collections::BTreeMap;

use futures::{TryStreamExt, stream};
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::http::{gather, pages};
use zirbana_accounts::{Provider, ProviderError};

use super::{Charge, Measure, Period, Price};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Sku {
    pub id: String,
    pub attributes: BTreeMap<String, String>,
    pub prices: Vec<Price>,
}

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

impl Rate {
    fn prices(self, sku: &str) -> impl Iterator<Item = Price> + use<> {
        let billed = match self.unit.as_str() {
            "ITEM_PER_SECOND" => Some((Measure::Item, Period::Second)),
            "ITEM_PER_HOUR" => Some((Measure::Item, Period::Hour)),
            "GIB_PER_HOUR" => Some((Measure::Gibibyte, Period::Hour)),
            _ => None,
        };
        let quote = {
            let sku = sku.to_owned();
            move |amount, charge, measure, period| Price { measure, ..Price::public(sku.clone(), self.currency.clone(), amount, charge, period) }
        };
        let cap = self.monthly_cap.filter(|amount| *amount > Decimal::ZERO);
        billed.into_iter().flat_map(move |(measure, period)| {
            let cap = cap.map(|amount| quote(amount, Charge::Cap, measure, Period::Month));
            core::iter::once(quote(self.amount, Charge::Usage, measure, period)).chain(cap).collect::<Vec<_>>()
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn skus(client: &Client, group: &str, filters: &[(&str, &str)]) -> (Vec<Sku>, Option<ProviderError>) {
    let filters = filters.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>();
    let listed = pages(Provider::Digitalocean, None, async |token: Option<String>| {
        let cursor = token.as_deref().map(|token| ("page_token", token));
        let query = filters.iter().map(|filter| ("filter", filter.as_str())).chain([("page_size", "100")]).chain(cursor).collect::<Vec<_>>();
        let page = client.get::<Page>(["catalog", "product-groups", group, "skus"], &query).await?;
        Ok((page.skus, Ok(page.next_page_token.filter(|next| !next.is_empty()).map(Some))))
    });
    gather(listed.map_ok(|page| stream::iter(page.into_iter().map(|native| Ok(sku(native))))).try_flatten()).await
}

fn sku(listed: Listed) -> Sku {
    let Listed { sku: id, attributes, prices } = listed;
    let prices = prices.into_iter().flat_map(|rate| rate.prices(&id)).collect();
    Sku { id, attributes: attributes.into_iter().map(|attribute| (attribute.name, attribute.value)).collect(), prices }
}
