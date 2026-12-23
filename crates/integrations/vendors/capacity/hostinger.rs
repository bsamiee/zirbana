use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::Itertools;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana::provider::hostinger::Vps;

use crate::account::Provider;
use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, PriceScope, Storage};
use crate::compute::hostinger::VpsClient;
use crate::errors::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    metadata: Option<serde_json::Map<String, serde_json::Value>>,
    prices: Option<Vec<CatalogPrice>>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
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
pub(crate) struct DataCenter {
    id: NonZero<u64>,
    location: Option<String>,
}

impl CatalogPrice {
    fn quote(self) -> Option<Price> {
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

fn incomplete_price(product: &str) -> String { format!("The Hostinger billing catalog did not report a complete price for {product}") }

fn plan(items: Vec<Plan>, vps: &Vps) -> Result<Plan, VendorsError> {
    items
        .into_iter()
        .filter(|plan| plan.id.as_deref() == Some(vps.plan.as_str()))
        .at_most_one()
        .map_err(|_| VendorsError::Ambiguous { provider: Provider::Hostinger, resource: format!("VPS plan {}", vps.plan) })?
        .ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: vps.plan.clone(), location: "the VPS billing catalog".to_owned() })
}

pub(crate) async fn purchase_price(vps: &Vps, price: &str, client: &VpsClient) -> Result<Price, VendorsError> {
    plan(client.catalog().await?, vps)?
        .prices
        .into_iter()
        .flatten()
        .filter(|item| item.id.as_deref() == Some(price))
        .at_most_one()
        .map_err(|_| VendorsError::Ambiguous { provider: Provider::Hostinger, resource: format!("price {price} for VPS plan {}", vps.plan) })?
        .ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: price.to_owned(), location: vps.plan.clone() })?
        .quote()
        .ok_or_else(|| VendorsError::Capacity { target: vps.plan.clone(), reason: incomplete_price(price) })
}

pub(super) async fn observe(vps: &Vps, client: &VpsClient) -> Result<Offering, VendorsError> {
    let provider = Provider::Hostinger;
    let (items, centers) = future::join(client.catalog(), client.data_centers()).await;
    let plan = plan(items?, vps)?;
    let place = |id: NonZero<u64>, country, availability| Place { location: Location::DataCenter { country }, id: id.to_string(), availability };
    let listed = |center: &DataCenter| place(center.id, center.location.clone().filter(|country| !country.trim().is_empty()), Availability::Listed);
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
            price.quote().ok_or_else(|| incomplete_price(product.as_deref().filter(|id| !id.trim().is_empty()).unwrap_or(&vps.plan)))
        })
        .partition_result();
    let spec = |name| {
        let field = plan.metadata.as_ref()?.get(name)?;
        field.as_u64().or_else(|| field.as_str()?.trim().parse().ok()).filter(|count| *count > 0)
    };
    let vcpus = spec("cpus").and_then(|cpus| cpus.try_into().ok());
    let memory_bytes = spec("memory").and_then(|mib| mib.checked_mul(MIB));
    let architectures = vec![
        plan.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("architecture"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|arch| !arch.is_empty())
            .map_or(Arch::Amd64, super::architecture),
    ];
    let storage = spec("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included);
    let unresolved = centers.err().map(|error| error.to_string()).into_iter().collect();
    pricing_unresolved.extend((prices.is_empty() && pricing_unresolved.is_empty()).then(|| "The Hostinger billing catalog did not report a price for this plan".to_owned()));
    Ok(Offering {
        hardware: Hardware { vcpus, memory_bytes, architectures, ..Hardware::default() },
        unresolved,
        storage,
        places,
        prices,
        pricing_unresolved,
        ..Offering::new(provider, vps.plan.clone())
    })
}
