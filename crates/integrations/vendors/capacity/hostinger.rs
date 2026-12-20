use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::Itertools;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_document::provider::hostinger::Vps;

use crate::account::Provider;
use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, PriceScope, Storage};
use crate::compute::hostinger::VpsClient;
use crate::error::VendorsError;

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

fn plan(items: Vec<Plan>, vps: &Vps) -> Result<Plan, VendorsError> {
    items.into_iter().filter(|plan| plan.id.as_deref() == Some(vps.plan.as_str())).exactly_one().map_err(|_| VendorsError::MissingOffering {
        provider: Provider::Hostinger,
        sku: vps.plan.clone(),
        location: "the VPS billing catalog".to_owned(),
    })
}

pub(crate) async fn purchase_price(vps: &Vps, price: &str, client: &VpsClient) -> Result<Price, VendorsError> {
    plan(client.catalog().await?, vps)?
        .prices
        .into_iter()
        .flatten()
        .filter(|item| item.id.as_deref() == Some(price))
        .exactly_one()
        .ok()
        .and_then(CatalogPrice::quote)
        .ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Hostinger, sku: price.to_owned(), location: vps.plan.clone() })
}

pub(super) async fn observe(vps: &Vps, client: &VpsClient) -> Result<Offering, VendorsError> {
    let provider = Provider::Hostinger;
    let (items, centers) = future::join(client.catalog(), client.data_centers()).await;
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
    let architectures = vec![plan.metadata.as_ref().and_then(|metadata| metadata.get("architecture")).and_then(serde_json::Value::as_str).map_or(Arch::Amd64, super::architecture)];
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
