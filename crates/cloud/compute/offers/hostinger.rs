use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::{Location, ProviderError, Scope};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Charge, Estimate, Price};

use super::{Availability, Catalog, MachineOrder, Offer, Place, Storage, notes};
use crate::machines::hostinger::{
    Account, Launch, PROVIDER,
    plans::{PlanPrice, plans},
};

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
        quoted(plan, plans.iter().filter(|offer| offer.id.as_deref() == Some(plan)).flat_map(|offer| offer.prices.iter().flatten()), price)
    }
}

fn quoted<'plan>(plan: &str, prices: impl Iterator<Item = &'plan PlanPrice>, price: &str) -> Result<Price, ProviderError> {
    let selected = PROVIDER.unique(format_args!("price {price} for VPS plan {plan}"), prices.filter(|item| item.id.as_deref() == Some(price)))?;
    selected.and_then(|price| price.price(plan)).ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog lists no complete price of this plan under that name"))
}

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let term = machine.and_then(MachineOrder::launch::<Launch>).map(|launch| launch.price.as_str());
        let (plans, centers) = future::join(plans(&self.client), self.client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
        let notes = notes([centers.as_ref().err()]);
        let selected = self.location().region.as_ref();
        let place = |id: String, country: Option<String>, availability| Place { location: Location { region: Some(id), zone: None }, country, availability };
        let locations = centers.as_deref().unwrap_or_default().iter().map(|center| place(center.id.to_string(), center.location.clone(), Availability::Unknown));
        let mut locations = locations.filter(|center| selected.is_none() || center.location.region.as_ref() == selected).peekable();
        let unknown = selected.filter(|_| locations.peek().is_none()).map(|id| place(id.clone(), None, if centers.is_ok() { Availability::Unavailable } else { Availability::Unknown }));
        let locations = locations.chain(unknown).collect::<BTreeSet<_>>();
        let plans = plans?;
        let selected = plans.iter().filter_map(|plan| plan.id.clone().map(|id| (id, plan))).filter(|(id, _)| name.is_none_or(|name| id == name));
        let offers = selected.map(|(id, plan)| {
            let estimate = match term {
                Some(term) => quoted(&id, plan.prices.iter().flatten(), term)?.into(),
                None => {
                    let (terms, incomplete): (Vec<_>, Vec<_>) = plan.prices.iter().flatten().partition_map(|price| price.term().map_or(Either::Right(price), Either::Left));
                    let missing = terms.is_empty() || !incomplete.is_empty();
                    let missing = missing.then(|| Gap::Omitted(format!("the billing catalog holds no complete price for {id}. hPanel shows it before an order")));
                    let prices = terms.into_iter().into_group_map().into_iter().map(|(currency, terms)| Price { product: id.clone(), charge: Charge::Prepaid { currency, terms } });
                    Estimate { prices: prices.collect(), gaps: missing.into_iter().collect() }
                }
            };
            let untaxed = (!estimate.prices.is_empty()).then(|| "Hostinger adds VAT to each amount when it is ordered".to_owned());
            Ok(Offer {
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
        offers.collect()
    }
}
