use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_document::hostinger::Vps;

use crate::capacity::{Availability, Charge, Location, Offering, Period, Place, Price, PriceScope, Storage};
use crate::{Provider, VendorsError, client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Plan {
    id: Option<String>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(vps: &Vps, token: &str) -> Result<Offering, VendorsError> {
    let provider = Provider::Hostinger;
    let client = client()?;
    let catalog = client.get("https://developers.hostinger.com/api/billing/v1/catalog").query(&[("category", "VPS")]).bearer_auth(token);
    let centers = requested::<Vec<DataCenter>>(provider, client.get("https://developers.hostinger.com/api/vps/v1/data-centers").bearer_auth(token));
    let (catalog, centers) = future::join(requested::<Vec<Plan>>(provider, catalog), centers).await;
    let plan = catalog?.into_iter().find(|plan| plan.id.as_deref() == Some(&vps.plan)).ok_or_else(|| VendorsError::MissingOffering {
        provider,
        sku: vps.plan.clone(),
        location: "the VPS billing catalog".to_owned(),
    })?;
    let place = |id: NonZero<u64>, country, availability| Place { location: Location::DataCenter { country }, id: id.to_string(), availability };
    let listed = |center: &DataCenter| place(center.id, center.location.clone(), Availability::Listed);
    let places = match (vps.data_center, centers.as_ref()) {
        (Some(id), Ok(centers)) => [centers.iter().find(|center| center.id == id).map_or_else(|| place(id, None, Availability::Unavailable), listed)].into(),
        (Some(id), Err(_)) => [place(id, None, Availability::Unconfirmed)].into(),
        (None, Ok(centers)) => centers.iter().map(listed).collect(),
        (None, Err(_)) => BTreeSet::new(),
    };
    let decimal = |cents| Decimal::new(cents, 2);
    let (prices, mut pricing_unresolved): (Vec<_>, Vec<_>) = itertools::Itertools::partition_result(plan.prices.into_iter().flatten().map(|price| {
        let product = price.id.filter(|id| !id.is_empty()).unwrap_or_else(|| vps.plan.clone());
        let cents = price.price.filter(|amount| *amount >= 0);
        let currency = price.currency.filter(|currency| !currency.is_empty());
        price
            .period_unit
            .zip(currency.zip(cents))
            .and_then(|(period, (currency, amount))| {
                let count = match period {
                    Period::Once => 1,
                    _ => price.period.filter(|count| *count > 0)?,
                };
                let first_amount = price.first_period_price.filter(|initial| *initial >= 0).map(decimal);
                Some(Price { product: product.clone(), scope: PriceScope::Account, currency, amount: decimal(amount), charge: Charge::Prepaid, period, count, first_amount })
            })
            .ok_or_else(|| format!("The Hostinger billing catalog did not report a complete price for {product}"))
    }));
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
        provider,
        sku: vps.plan.clone(),
        vcpus,
        sustained_vcpus: None,
        catalog_free_tier_eligible: None,
        memory_bytes,
        gpus: None,
        architectures: Vec::new(),
        quotas: Vec::new(),
        unresolved,
        storage,
        places,
        prices,
        pricing_unresolved,
    })
}
