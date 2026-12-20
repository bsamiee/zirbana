use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::Itertools;
use reqwest::{Client, RequestBuilder};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_document::provider::hostinger::Vps;

use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, PriceScope, Storage};
use crate::account::Provider;
use crate::error::VendorsError;
use crate::http::{client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Plan {
    id: Option<String>,
    name: Option<String>,
    metadata: Option<serde_json::Map<String, serde_json::Value>>,
    prices: Option<Vec<CatalogPrice>>,
}

#[serde_as]
#[derive(Deserialize)]
struct CatalogPrice {
    id: Option<String>,
    currency: Option<String>,
    price: Option<i64>,
    first_period_price: Option<i64>,
    period: Option<u32>,
    #[serde_as(as = "DefaultOnError")]
    #[serde(default)]
    period_unit: Option<Period>,
}

#[derive(Deserialize)]
struct DataCenter {
    id: NonZero<u64>,
    location: Option<String>,
}

impl CatalogPrice {
    fn quote(self) -> Option<Price> {
        let period = self.period_unit?;
        Some(Price {
            product: self.id.filter(|id| !id.is_empty())?,
            scope: PriceScope::Account,
            currency: self.currency.filter(|currency| !currency.is_empty())?,
            amount: Decimal::new(self.price.filter(|amount| *amount >= 0)?, 2),
            charge: Charge::Prepaid,
            period,
            count: match period {
                Period::Once => 1,
                _ => self.period.filter(|count| *count > 0)?,
            },
            first_amount: self.first_period_price.filter(|amount| *amount >= 0).map(|amount| Decimal::new(amount, 2)),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn catalog(http: &Client, token: &str) -> Result<Vec<Plan>, VendorsError> {
    requested(Provider::Hostinger, http.get("https://developers.hostinger.com/api/billing/v1/catalog").query(&[("category", "VPS")]).bearer_auth(token)).await
}

pub(crate) async fn identify_plan(request: RequestBuilder, observed: &str) -> Result<String, VendorsError> {
    requested::<Vec<Plan>>(Provider::Hostinger, request)
        .await?
        .into_iter()
        .filter_map(|plan| {
            let id = plan.id?;
            (id == observed || plan.name.as_deref() == Some(observed)).then_some(id)
        })
        .unique()
        .exactly_one()
        .map_err(|_| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: observed.to_owned(), location: "the VPS billing catalog".to_owned() })
}

fn plan(items: Vec<Plan>, vps: &Vps) -> Result<Plan, VendorsError> {
    items.into_iter().filter(|plan| plan.id.as_deref() == Some(vps.plan.as_str())).exactly_one().map_err(|_| VendorsError::MissingOffering {
        provider: Provider::Hostinger,
        sku: vps.plan.clone(),
        location: "the VPS billing catalog".to_owned(),
    })
}

pub(crate) async fn purchase_price(vps: &Vps, price: &str, token: &str) -> Result<Price, VendorsError> {
    plan(catalog(&client()?, token).await?, vps)?
        .prices
        .into_iter()
        .flatten()
        .filter(|item| item.id.as_deref() == Some(price))
        .exactly_one()
        .ok()
        .and_then(CatalogPrice::quote)
        .ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: price.to_owned(), location: vps.plan.clone() })
}

pub async fn observe(vps: &Vps, token: &str) -> Result<Offering, VendorsError> {
    let provider = Provider::Hostinger;
    let client = client()?;
    let centers = requested::<Vec<DataCenter>>(provider, client.get("https://developers.hostinger.com/api/vps/v1/data-centers").bearer_auth(token));
    let (items, centers) = future::join(catalog(&client, token), centers).await;
    let plan = plan(items?, vps)?;
    let place = |id: NonZero<u64>, country, availability| Place { location: Location::DataCenter { country }, id: id.to_string(), availability };
    let listed = |center: &DataCenter| place(center.id, center.location.clone(), Availability::Listed);
    let places = match (vps.data_center, centers.as_ref()) {
        (Some(id), Ok(centers)) => [centers.iter().find(|center| center.id == id).map_or_else(|| place(id, None, Availability::Unavailable), listed)].into(),
        (Some(id), Err(_)) => [place(id, None, Availability::Unconfirmed)].into(),
        (None, Ok(centers)) => centers.iter().map(listed).collect(),
        (None, Err(_)) => BTreeSet::new(),
    };
    let (prices, mut pricing_unresolved): (Vec<_>, Vec<_>) = plan
        .prices
        .into_iter()
        .flatten()
        .map(|price| {
            let product = price.id.clone();
            price.quote().ok_or_else(|| format!("The Hostinger billing catalog did not report a complete price for {}", product.as_deref().unwrap_or(&vps.plan)))
        })
        .partition_result();
    let spec = |name| {
        let field = plan.metadata.as_ref()?.get(name)?;
        field.as_u64().or_else(|| field.as_str()?.parse().ok()).filter(|count| *count > 0)
    };
    let vcpus = spec("cpus").and_then(|cpus| cpus.try_into().ok());
    let memory_bytes = spec("memory").and_then(|mib| mib.checked_mul(MIB));
    let storage = spec("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included);
    let unresolved = centers.err().map(|error| error.to_string()).into_iter().collect();
    pricing_unresolved.extend((prices.is_empty() && pricing_unresolved.is_empty()).then(|| "The Hostinger billing catalog did not report a price for this plan".to_owned()));
    Ok(Offering {
        hardware: Hardware { vcpus, memory_bytes, ..Hardware::default() },
        unresolved,
        storage,
        places,
        prices,
        pricing_unresolved,
        ..Offering::new(provider, vps.plan.clone())
    })
}
