use core::num::NonZero;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value};
use serde_with::{DefaultOnError, serde_as};
use zirbana_accounts::hostinger::cents;
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Charge, Estimate, Period, Price, Product};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, notes};
use crate::machines::hostinger::{Account, PROVIDER};
use crate::quotas::Allowance;
use crate::{hardware::Hardware, machines::Size};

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
    fn price(&self) -> Option<Price> {
        let period = self.period_unit?;
        Some(Price {
            product: self.id.clone()?,
            currency: self.currency.clone()?,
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
    pub(crate) async fn plans(&self) -> Result<&[Plan], ProviderError> {
        self.catalog.get_or_try_init(async || self.client.get(["billing", "v1", "catalog"], &[("category", "VPS")]).await).await.map(Vec::as_slice)
    }

    pub async fn quote(&self, plan: &str, price: &str) -> Result<Price, ProviderError> {
        let prices = self.plans().await?.iter().filter(|offer| offer.id.as_deref() == Some(plan)).flat_map(|offer| offer.prices.iter().flatten());
        let selected = PROVIDER.unique(format_args!("price {price} for VPS plan {plan}"), prices.filter(|item| item.id.as_deref() == Some(price)))?;
        selected.and_then(PlanPrice::price).ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog lists no complete price of this plan under that name"))
    }
}

impl Allowance for Account {}

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let (plans, centers) = future::join(self.plans(), self.client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
        let notes = notes([centers.as_ref().err()]);
        let selected = self.location().region.as_ref();
        let place = |id: String, country: Option<String>, availability| Location { kind: LocationKind::DataCenter { country }, id, availability };
        let locations = centers.as_deref().unwrap_or_default().iter().map(|center| place(center.id.to_string(), center.location.clone(), Availability::Unknown));
        let mut locations = locations.filter(|center| selected.is_none_or(|id| center.id == *id)).peekable();
        let unknown = selected.filter(|_| locations.peek().is_none()).map(|id| place(id.clone(), None, if centers.is_ok() { Availability::Unavailable } else { Availability::Unknown }));
        let locations = locations.chain(unknown).collect::<std::collections::BTreeSet<_>>();
        let offers = plans?.iter().filter_map(|plan| {
            let id = plan.id.clone().filter(|id| name.is_none_or(|name| id == name))?;
            let incomplete = || ProviderError::sdk(PROVIDER, "read a price")(format!("the billing catalog holds an incomplete price for {id}. hPanel shows it before an order"));
            let rates = plan.prices.iter().flatten().map(|price| price.price().ok_or_else(incomplete)).collect();
            let estimate = Estimate::of(&id, [&Product { rates, ..Product::default() }]);
            let untaxed = (!estimate.prices.is_empty()).then(|| "Hostinger adds VAT to each amount when it is ordered".to_owned());
            let count = |field: &str| plan.metadata.as_ref()?.get(field).and_then(|value| value.as_u64().or_else(|| value.as_str()?.trim().parse().ok())).filter(|count| *count > 0);
            Some(Offer {
                provider: PROVIDER,
                name: id,
                hardware: Hardware::sized(count("cpus"), count("memory")),
                storage: count("disk_space").and_then(|mib| mib.checked_mul(MIB)).map(Storage::Included),
                locations: locations.clone(),
                estimate,
                notes: notes.iter().cloned().chain(untaxed).collect(),
                ..
            })
        });
        Ok(offers.collect())
    }
}
