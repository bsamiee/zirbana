use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::hostinger::PROVIDER;
use zirbana_accounts::{Location, ProviderError, Scope};
use zirbana_costs::prices::{Charge, Price};
use zirbana_costs::{Gap, Partial};

use super::{Availability, Catalog, Offer, Place, Storage};
use crate::machines::MachineOrder;
use crate::machines::hostinger::{Account, Launch, plans::plans};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DataCenter {
    id: NonZero<u64>,
    location: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, machine: Option<&MachineOrder>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let term = machine.map(|machine| machine.launch::<Launch>(PROVIDER)).transpose()?.flatten().map(|launch| launch.price.as_str());
        let (plans, centers) = future::join(plans(&self.client), self.client.get::<Vec<DataCenter>>(["vps", "v1", "data-centers"], &[])).await;
        let gaps = centers.as_ref().err().map(Gap::from).into_iter().collect::<Vec<_>>();
        let selected = self.location().region.as_ref();
        let place = |id: String, country: Option<String>, availability| Place { location: Location { region: Some(id), .. }, country, availability };
        let locations = centers.as_deref().unwrap_or_default().iter().map(|center| place(center.id.to_string(), center.location.clone(), Availability::Unknown));
        let mut locations = locations.filter(|center| selected.is_none() || center.location.region.as_ref() == selected).peekable();
        let unknown = selected.filter(|_| locations.peek().is_none()).map(|id| place(id.clone(), None, if centers.is_ok() { Availability::Unavailable } else { Availability::Unknown }));
        let locations = locations.chain(unknown).collect::<BTreeSet<_>>();
        let plans = plans?;
        let selected = plans.iter().filter_map(|plan| plan.id.clone().map(|id| (id, plan))).filter(|(id, _)| name.is_none_or(|name| id == name));
        let offers = selected.map(|(id, plan)| {
            let prices = plan.prices.iter().flatten().filter(|price| term.is_none_or(|term| price.id.as_deref() == Some(term)));
            let (terms, incomplete): (Vec<_>, Vec<_>) = prices.map(|price| price.term().ok_or(())).partition_result();
            let is_missing = terms.is_empty() || !incomplete.is_empty();
            let refused = term.filter(|_| is_missing || terms.len() > 1);
            refused.map_or(Ok(()), |term| Err(PROVIDER.refuse(term, "the VPS catalog lists no complete price of this plan under that name")))?;
            let missing = is_missing.then(|| format!("the billing catalog holds no complete price for {id}. hPanel shows it before an order"));
            let price = (!terms.is_empty()).then(|| Price { product: id.clone(), charge: Charge::Prepaid { terms } });
            let untaxed = price.as_ref().map(|_| "Hostinger adds VAT to each amount when it is ordered".to_owned());
            Ok(Offer {
                provider: PROVIDER,
                name: id,
                hardware: plan.hardware(),
                storage: plan.disk_bytes().map(Storage::Included),
                locations: locations.clone(),
                estimate: Partial::from(price).omit(missing),
                notes: untaxed.into_iter().collect(),
                gaps: gaps.clone(),
                ..
            })
        });
        offers.collect()
    }
}
