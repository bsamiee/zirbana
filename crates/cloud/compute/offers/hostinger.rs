use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Availability, Charge, Location, LocationKind, Offer, Period, Price, PriceScope, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::hostinger::Machines;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    metadata: Option<serde_json::Map<String, serde_json::Value>>,
    prices: Option<Vec<PlanPrice>>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
struct PlanPrice {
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

impl PlanPrice {
    fn price(self) -> Option<Price> {
        let period = self.period_unit?;
        let first_amount = match self.first_period_price {
            Some(amount) if amount >= 0 => Some(Decimal::new(amount, 2)),
            Some(_) => return None,
            None => None,
        };
        Some(Price {
            product: self.id.filter(|id| !id.trim().is_empty())?,
            scope: PriceScope::Account,
            currency: self.currency.filter(|currency| !currency.trim().is_empty())?,
            amount: Decimal::new(self.price.filter(|amount| *amount >= 0)?, 2),
            charge: Charge::Prepaid,
            period,
            count: match period {
                Period::Once => 1,
                _ => self.period.filter(|count| *count > 0)?,
            },
            first_amount,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(machines: &Machines, _at: Timestamp) -> Result<Offer, ProviderError> {
    let client = &machines.client;
    let (items, centers) = future::join(plans(client), client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
    let plan = find_plan(items?, &machines.plan)?;
    let locate = |id: NonZero<u64>, country, availability| Location { kind: LocationKind::DataCenter { country }, id: id.to_string(), availability };
    let listed = |center: &DataCenter| locate(center.id, center.location.clone().filter(|country| !country.trim().is_empty()), Availability::Unknown);
    let locations = match (machines.data_center, centers.as_ref()) {
        (Some(id), Ok(centers)) => [centers.iter().find(|center| center.id == id).map_or_else(|| locate(id, None, Availability::Unavailable), listed)].into(),
        (Some(id), Err(_)) => [locate(id, None, Availability::Unknown)].into(),
        (None, Ok(centers)) => centers.iter().map(listed).collect(),
        (None, Err(_)) => BTreeSet::new(),
    };
    let (prices, mut price_warnings): (Vec<_>, Vec<_>) = plan
        .prices
        .into_iter()
        .flatten()
        .map(|price| {
            let product = price.id.clone();
            price.price().ok_or_else(|| incomplete_price(product.as_deref().filter(|id| !id.trim().is_empty()).unwrap_or(&machines.plan)))
        })
        .partition_result();
    let spec = |name| {
        let field = plan.metadata.as_ref()?.get(name)?;
        field.as_u64().or_else(|| field.as_str()?.trim().parse().ok()).filter(|count| *count > 0)
    };
    let vcpus = spec("cpus").and_then(|cpus| cpus.try_into().ok());
    let memory_bytes = spec("memory").and_then(|mib| mib.checked_mul(MIB));
    let architectures = plan
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("architecture"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|arch| !arch.is_empty())
        .map(architecture)
        .into_iter()
        .collect();
    let storage = spec("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included);
    let warnings = centers.err().map(|error| error.to_string()).into_iter().collect();
    price_warnings.extend((prices.is_empty() && price_warnings.is_empty()).then(|| "The Hostinger billing catalog did not report a price for this plan".to_owned()));
    Ok(Offer { hardware: Hardware { vcpus, memory_bytes, architectures, ..Hardware::default() }, storage, locations, prices, warnings, price_warnings, ..Offer::new(PROVIDER, machines.plan.clone()) })
}

pub(crate) async fn plans(client: &Client) -> Result<Vec<Plan>, ProviderError> { client.get(["billing", "v1", "catalog"], &[("category", "VPS")]).await }

pub(crate) async fn price(client: &Client, name: &str, price: &str) -> Result<Price, ProviderError> {
    find_plan(plans(client).await?, name)?
        .prices
        .into_iter()
        .flatten()
        .filter(|item| item.id.as_deref() == Some(price))
        .at_most_one()
        .map_err(|_| ProviderError::ambiguous(PROVIDER, format!("price {price} for VPS plan {name}")))?
        .ok_or_else(|| ProviderError::configuration(PROVIDER, price, "the VPS catalog does not list it"))?
        .price()
        .ok_or_else(|| ProviderError::configuration(PROVIDER, name, "the billing catalog has no complete price"))
}

fn find_plan(items: Vec<Plan>, name: &str) -> Result<Plan, ProviderError> {
    items
        .into_iter()
        .filter(|plan| plan.id.as_deref() == Some(name))
        .at_most_one()
        .map_err(|_| ProviderError::ambiguous(PROVIDER, format!("VPS plan {name}")))?
        .ok_or_else(|| ProviderError::configuration(PROVIDER, name, "the VPS catalog does not list it"))
}

fn incomplete_price(product: &str) -> String { format!("The Hostinger billing catalog did not report a complete price for {product}") }
