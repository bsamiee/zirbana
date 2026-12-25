use core::slice;
use std::error::Report;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_costs::prices::digitalocean::skus;
use zirbana_costs::prices::{Charge, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::Hardware;
use crate::machines;
use crate::machines::digitalocean::{Gpus, PROVIDER};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Size {
    slug: String,
    available: bool,
    regions: Vec<String>,
    vcpus: u32,
    memory: u64,
    disk: u64,
    gpu_info: Option<Gpus>,
    price_hourly: f32,
    price_monthly: f32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    async fn offers(&self, size: Option<&machines::Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let (sizes, account) = future::join(self.client.list::<Size>(["sizes"], []), self.client.account()).await;
        let is_locked = account.as_ref().is_ok_and(|account| account.status == "locked");
        let warnings = account.err().iter().map(|error| Report::new(error).to_string()).collect::<Vec<_>>();
        let listed = sizes?.into_iter().filter(|listed| name.is_none_or(|name| listed.slug == name));
        Ok(listed.map(|listed| Offer { warnings: warnings.clone(), ..listed.offer(self.location.region.as_ref(), is_locked) }).collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let group = match kind {
            None | Some("b1") => "volume-volumes",
            Some("snapshot") => "volume-volume-snapshots",
            Some(kind) => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("the catalog prices standard volumes alone"))),
        };
        skus(&self.client, &[group]).await.prices()
    }
}

impl Size {
    fn prices(&self) -> Vec<Price> {
        let dollars = |amount: f32| amount.to_string().parse::<Decimal>().ok().filter(|amount| *amount > Decimal::ZERO);
        let usage = dollars(self.price_hourly).map(|amount| Price { product: self.slug.clone(), currency: "USD".to_owned(), amount, period: Period::Hour, .. });
        let within_a_month = |hours: Decimal| hours.round() < Decimal::from(31 * 24);
        let cap = usage.as_ref().zip(dollars(self.price_monthly)).filter(|(hourly, monthly)| within_a_month(*monthly / hourly.amount));
        let cap = cap.map(|(hourly, amount)| Price { amount, charge: Charge::Cap, period: Period::Month, ..hourly.clone() });
        usage.into_iter().chain(cap).collect()
    }

    fn offer(self, selected: Option<&String>, is_locked: bool) -> Offer {
        let locations = selected.map_or(self.regions.as_slice(), slice::from_ref).iter().map(|region| {
            let is_sold = !is_locked && self.available && self.regions.contains(region);
            Location { kind: LocationKind::Region, id: region.clone(), availability: if is_sold { Availability::Offered } else { Availability::Unavailable } }
        });
        let prices = self.prices();
        Offer {
            provider: PROVIDER,
            name: self.slug,
            hardware: Hardware { gpus: self.gpu_info.as_ref().map_or(Some(0), |gpu| gpu.count), architectures: vec![Arch::Amd64], ..Hardware::sized(Some(self.vcpus), Some(self.memory)) },
            storage: self.disk.checked_mul(GIB).filter(|&bytes| bytes > 0).map(Storage::Included),
            locations: locations.collect(),
            prices,
            ..
        }
    }
}
