use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value};
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::hostinger::{Client, cents};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Charge, Period, Price, PriceScope};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::hostinger::{Account, PROVIDER};
use crate::quotas::Allowance;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Plan {
    pub(crate) id: Option<String>,
    pub(crate) name: Option<String>,
    metadata: Option<Map<String, Value>>,
    prices: Option<Vec<PlanPrice>>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
struct PlanPrice {
    id: Option<String>,
    currency: Option<String>,
    #[serde(default, deserialize_with = "cents")]
    price: Option<Decimal>,
    #[serde(default, deserialize_with = "cents")]
    first_period_price: Option<Decimal>,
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
        Some(Price {
            product: self.id?,
            scope: PriceScope::Account,
            currency: self.currency?,
            amount: self.price?,
            charge: Charge::Prepaid,
            period,
            count: if period == Period::Once { 1 } else { self.period? },
            first_amount: self.first_period_price,
            ..
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn quote(&self, plan: &str, price: &str) -> Result<Price, ProviderError> {
        let sold = plans(&self.client).await?.into_iter().filter(|held| held.id.as_deref() == Some(plan)).flat_map(|held| held.prices.into_iter().flatten());
        let listed = PROVIDER.unique(format_args!("price {price} for VPS plan {plan}"), sold.filter(|item| item.id.as_deref() == Some(price)))?;
        listed.and_then(PlanPrice::price).ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog lists no complete price of this plan under that name"))
    }
}

impl Allowance for Account {}

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let (plans, centers) = future::join(plans(&self.client), self.client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
        let warnings = centers.as_ref().err().map(ToString::to_string).into_iter().collect::<Vec<_>>();
        let selected = self.location().region.as_ref();
        let listed = centers.as_deref().unwrap_or_default().iter().filter(|center| selected.is_none_or(|id| center.id.to_string() == *id));
        let listed = listed.map(|center| (center.id.to_string(), center.location.clone(), Availability::Unknown)).collect::<Vec<_>>();
        let unlisted = selected.filter(|_| listed.is_empty()).map(|id| (id.clone(), None, if centers.is_ok() { Availability::Unavailable } else { Availability::Unknown }));
        let locations = listed.into_iter().chain(unlisted).map(|(id, country, availability)| Location { kind: LocationKind::DataCenter { country }, id, availability }).collect::<BTreeSet<_>>();
        let sold = plans?.into_iter().filter(|plan| plan.id.is_some() && name.is_none_or(|name| plan.id.as_deref() == Some(name)));
        Ok(sold.map(|plan| Offer { locations: locations.clone(), warnings: warnings.clone(), ..plan.offer() }).collect())
    }
}

impl Plan {
    pub(crate) fn sells(&self, price: &str) -> bool { self.prices.iter().flatten().any(|item| item.id.as_deref() == Some(price)) }

    fn offer(self) -> Offer {
        let name = self.id.unwrap_or_default();
        let quoted = self.prices.into_iter().flatten().map(|price| price.price().ok_or_else(|| format!("The billing catalog holds an incomplete price for {name}")));
        let (prices, incomplete): (Vec<_>, Vec<_>) = quoted.partition_result();
        let unpriced = (prices.is_empty() && incomplete.is_empty()).then(|| format!("The billing catalog names no price for {name}"));
        let untaxed = (!prices.is_empty()).then(|| "Hostinger adds VAT to each amount when it is ordered".to_owned());
        let stated = |field: &str| self.metadata.as_ref()?.get(field);
        let count = |field: &str| stated(field).and_then(|value| value.as_u64().or_else(|| value.as_str()?.trim().parse().ok())).filter(|count| *count > 0);
        Offer {
            provider: PROVIDER,
            name,
            hardware: Hardware { architectures: stated("architecture").and_then(Value::as_str).map(architecture).into_iter().collect(), ..Hardware::sized(count("cpus"), count("memory")) },
            storage: count("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included),
            locations: BTreeSet::new(),
            prices,
            price_warnings: incomplete.into_iter().chain(unpriced).chain(untaxed).collect(),
            ..
        }
    }
}

pub(crate) async fn plans(client: &Client) -> Result<Vec<Plan>, ProviderError> { client.get(["billing", "v1", "catalog"], &[("category", "VPS")]).await }
