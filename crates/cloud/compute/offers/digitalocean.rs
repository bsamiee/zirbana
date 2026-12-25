use core::num::NonZero;
use core::slice;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Team;
use zirbana_costs::prices::digitalocean::skus;
use zirbana_costs::prices::{Charge, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, notes};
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
        let notes = notes([account.as_ref().err()]);
        let selected = self.location.region.as_ref();
        let offers = sizes?.into_iter().filter(|listed| name.is_none_or(|name| listed.slug == name)).map(|listed| {
            let locations = selected.map_or(listed.regions.as_slice(), slice::from_ref).iter().map(|region| {
                let is_sold = !is_locked && listed.available && listed.regions.contains(region);
                Location { kind: LocationKind::Region, id: region.clone(), availability: if is_sold { Availability::Offered } else { Availability::Unavailable } }
            });
            let prices = listed.prices();
            Offer {
                provider: PROVIDER,
                name: listed.slug,
                hardware: Hardware { gpus: listed.gpu_info.as_ref().map_or(Some(0), |gpu| gpu.count), architectures: vec![Arch::Amd64], ..Hardware::sized(Some(listed.vcpus), Some(listed.memory)) },
                storage: listed.disk.checked_mul(GIB).filter(|&bytes| bytes > 0).map(Storage::Included),
                locations: locations.collect(),
                prices,
                notes: notes.clone(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: NonZero<u64>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        match kind {
            None | Some("b1") => skus(&self.client, &["volume-volumes"]).await.prices(),
            Some(_) => Ok(Vec::new()),
        }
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
}
