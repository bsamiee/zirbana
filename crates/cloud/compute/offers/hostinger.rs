use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Charge, Estimate, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, listed, notes};
use crate::machines::Size;
use crate::machines::hostinger::{Account, Launch, PROVIDER, plans::plans};
use crate::quotas::{Allowance, MachineOrder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DataCenter {
    id: NonZero<u64>,
    location: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn quote(&self, plan: &str, price: &str) -> Result<Price, ProviderError> {
        let plans = plans(&self.client).await?;
        let prices = plans.iter().filter(|offer| offer.id.as_deref() == Some(plan)).flat_map(|offer| offer.prices.iter().flatten());
        let selected = PROVIDER.unique(format_args!("price {price} for VPS plan {plan}"), prices.filter(|item| item.id.as_deref() == Some(price)))?;
        selected.and_then(|price| price.price(plan)).ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog lists no complete price of this plan under that name"))
    }
}

impl Allowance for Account {}

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let (plans, centers) = future::join(plans(&self.client), self.client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
        let notes = notes([centers.as_ref().err()]);
        let selected = self.location().region.as_ref();
        let place = |id: String, country: Option<String>, availability| Location { kind: LocationKind::DataCenter { country }, id, availability };
        let locations = centers.as_deref().unwrap_or_default().iter().map(|center| place(center.id.to_string(), center.location.clone(), Availability::Unknown));
        let mut locations = locations.filter(|center| selected.is_none_or(|id| center.id == *id)).peekable();
        let unknown = selected.filter(|_| locations.peek().is_none()).map(|id| place(id.clone(), None, if centers.is_ok() { Availability::Unavailable } else { Availability::Unknown }));
        let locations = locations.chain(unknown).collect::<BTreeSet<_>>();
        let plans = plans?;
        let offers = plans.iter().filter_map(|plan| {
            let id = plan.id.clone().filter(|id| name.is_none_or(|name| id == name))?;
            let (terms, incomplete): (Vec<_>, Vec<_>) = plan.prices.iter().flatten().partition_map(|price| price.term().map_or(Either::Right(price), Either::Left));
            let missing = terms.is_empty() || !incomplete.is_empty();
            let missing = missing.then(|| format!("the billing catalog holds no complete price for {id}. hPanel shows it before an order"));
            let prices = terms.into_iter().into_group_map().into_iter().map(|(currency, terms)| Price { product: id.clone(), currency, charge: Charge::Prepaid { terms } });
            let estimate = Estimate { prices: prices.collect(), omissions: missing.into_iter().collect(), .. };
            let untaxed = (!estimate.prices.is_empty()).then(|| "Hostinger adds VAT to each amount when it is ordered".to_owned());
            Some(Offer {
                provider: PROVIDER,
                name: id,
                hardware: plan.hardware(),
                storage: plan.disk_bytes().map(Storage::Included),
                locations: locations.clone(),
                estimate,
                notes: notes.iter().cloned().chain(untaxed).collect(),
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> {
        let offer = listed(self, machine.size, at).await?;
        let Some(Launch { price, .. }) = machine.launch::<Launch>() else { return Ok(offer) };
        Ok(Offer { estimate: self.quote(&offer.name, price).await?.into(), ..offer })
    }
}
