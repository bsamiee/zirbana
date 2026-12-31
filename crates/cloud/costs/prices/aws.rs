use core::future::ready;
use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_pricing::Client;
use aws_sdk_pricing::config::{Builder, Region};
use aws_sdk_pricing::types::{Filter, FilterType};
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::aws::{Account, home_region, items};
use zirbana_accounts::{Cache, Provider, ProviderError, Refusal, http::parse};

use super::{Measure, PriceList, Product, Query, Tier, UnitPrice};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Entry {
    product: Description,
    #[serde(default)]
    #[serde_as(as = "DefaultOnError")]
    terms: Terms,
}

#[derive(Deserialize)]
struct Description {
    #[serde(default)]
    sku: String,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct Terms {
    #[serde(rename = "OnDemand", default)]
    on_demand: BTreeMap<String, OnDemand>,
}

#[derive(Deserialize)]
struct OnDemand {
    #[serde(rename = "priceDimensions")]
    dimensions: BTreeMap<String, Dimension>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dimension {
    description: String,
    unit: String,
    begin_range: Decimal,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl PriceList for Account {
    fn cache(&self) -> &Cache { &self.cache }

    async fn read(&self, query: Query<'_>, _: Date) -> Result<Vec<Product>, ProviderError> {
        let terms = query.terms.iter().copied().chain(query.region.map(|region| ("regionCode", region)));
        let filters = terms.map(|(field, value)| Filter::builder().field(field).value(value).r#type(FilterType::TermMatch).build()).collect::<Result<Vec<_>, _>>();
        let filters = filters.map_err(ProviderError::sdk(Provider::Aws, "build a price list query"))?;
        let region = self.config().region().map_or("", AsRef::as_ref);
        let home = home_region(region);
        (home != "us-gov-west-1").ok_or_else(|| Provider::Aws.refuse(region, Refusal::Unsupported("AWS GovCloud has no price list endpoint")))?;
        let client = Client::from_conf(Builder::from(self.config()).region(Region::new(home)).build());
        let listed = items(client.get_products().service_code(query.service).set_filters(Some(filters)).into_paginator().items().send());
        let decoded = |entry: String| ready(parse::<Entry>(entry.as_bytes()).map(Product::from).map_err(ProviderError::sdk(Provider::Aws, "decode a price list product")));
        let listed = listed.and_then(decoded);
        listed.try_filter(|product| ready(product.attribute("marketoption").is_none_or(|market| market == "OnDemand"))).try_collect().await
    }
}

impl From<Entry> for Product {
    fn from(Entry { product: Description { sku, attributes }, terms }: Entry) -> Self {
        let dimensions = terms.on_demand.into_values().flat_map(|term| term.dimensions).collect_vec();
        let name = dimensions.first().map_or(sku, |(code, dimension)| format!("{} ({code})", dimension.description));
        let rows = dimensions.iter().flat_map(|(_, Dimension { unit, begin_range, price_per_unit, .. })| {
            price_per_unit.iter().map(move |(currency, &amount)| (Tier { from: *begin_range, amount, .. }, currency.as_str(), unit.as_str()))
        });
        let regions = attributes.get("regionCode").map(|region| [region.clone()].into());
        Self { name, attributes, regions, unit_price: UnitPrice::listed(Measure::Gibibyte, rows) }
    }
}
