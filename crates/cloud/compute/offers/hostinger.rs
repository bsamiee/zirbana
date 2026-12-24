use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::MIB;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Charge, Measure, Period, Price, PriceScope};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::hostinger::{Account, PROVIDER};
use crate::quotas::Quota;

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
            measure: Measure::Item,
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

#[async_trait]
impl Catalog for Account {
    fn offers(&self, _: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> {
        let listed = async move {
            let (plans, centers) = future::join(plans(&self.client), centers(&self.client)).await;
            let offers = plans?.into_iter().filter(|plan| plan.id.is_some()).map(|plan| Ok(described(self, plan, &centers)));
            Ok::<_, ProviderError>(stream::iter(offers.collect::<Vec<_>>()))
        };
        listed.into_stream().try_flatten().boxed()
    }

    async fn offer(&self, size: &Size, _: Timestamp) -> Result<Offer, ProviderError> {
        let name = size.name(PROVIDER)?;
        let (plans, centers) = future::join(plans(&self.client), centers(&self.client)).await;
        Ok(described(self, find_plan(plans?, name)?, &centers))
    }

    async fn quotas(&self, _: &Size, _: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> { Ok((Vec::new(), vec!["Hostinger reports no account quota".to_owned()])) }
}

async fn centers(client: &Client) -> Result<Vec<DataCenter>, ProviderError> { client.get(["vps", "v1", "data-centers"], &[]).await }

fn described(account: &Account, plan: Plan, centers: &Result<Vec<DataCenter>, ProviderError>) -> Offer {
    let locate = |id: String, country, availability| Location { kind: LocationKind::DataCenter { country }, id, availability };
    let listed = |center: &DataCenter| locate(center.id.to_string(), center.location.clone().filter(|country| !country.trim().is_empty()), Availability::Unknown);
    let locations = match (&account.location().region, centers) {
        (Some(id), Ok(centers)) => [centers.iter().find(|center| center.id.to_string() == *id).map_or_else(|| locate(id.clone(), None, Availability::Unavailable), listed)].into(),
        (Some(id), Err(_)) => [locate(id.clone(), None, Availability::Unknown)].into(),
        (None, Ok(centers)) => centers.iter().map(listed).collect(),
        (None, Err(_)) => BTreeSet::new(),
    };
    let name = plan.id.unwrap_or_default();
    let (prices, incomplete): (Vec<_>, Vec<_>) = plan
        .prices
        .into_iter()
        .flatten()
        .map(|price| {
            let product = price.id.clone().filter(|id| !id.trim().is_empty()).unwrap_or_else(|| name.clone());
            price.price().ok_or_else(|| format!("The Hostinger billing catalog did not report a complete price for {product}"))
        })
        .partition_result();
    let stated = |field: &str| plan.metadata.as_ref()?.get(field);
    let count = |field: &str| stated(field).and_then(|value| value.as_u64().or_else(|| value.as_str()?.trim().parse().ok())).filter(|count| *count > 0);
    let unpriced = (prices.is_empty() && incomplete.is_empty()).then(|| "The Hostinger billing catalog did not report a price for this plan".to_owned());
    Offer {
        hardware: Hardware {
            vcpus: count("cpus").and_then(|cpus| cpus.try_into().ok()),
            memory_bytes: count("memory").and_then(|mib| mib.checked_mul(MIB)),
            architectures: stated("architecture").and_then(serde_json::Value::as_str).map(str::trim).filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
            ..Hardware::default()
        },
        storage: count("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included),
        locations,
        prices,
        warnings: centers.as_ref().err().map(ToString::to_string).into_iter().collect(),
        price_warnings: incomplete.into_iter().chain(unpriced).collect(),
        ..Offer::new(PROVIDER, name)
    }
}

pub(crate) async fn plans(client: &Client) -> Result<Vec<Plan>, ProviderError> { client.get(["billing", "v1", "catalog"], &[("category", "VPS")]).await }

pub(crate) async fn price(client: &Client, name: &str, price: &str) -> Result<Price, ProviderError> {
    let listed = find_plan(plans(client).await?, name)?.prices.into_iter().flatten().filter(|item| item.id.as_deref() == Some(price));
    let listed = PROVIDER.unique(format_args!("price {price} for VPS plan {name}"), listed)?.ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog does not list it"))?;
    listed.price().ok_or_else(|| PROVIDER.refuse(name, "the billing catalog has no complete price"))
}

fn find_plan(items: Vec<Plan>, name: &str) -> Result<Plan, ProviderError> {
    let named = items.into_iter().filter(|plan| plan.id.as_deref() == Some(name));
    PROVIDER.unique(format_args!("VPS plan {name}"), named)?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the VPS catalog does not list it")))
}
