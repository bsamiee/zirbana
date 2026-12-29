use core::slice;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::{ProviderError, digitalocean::Client, digitalocean::Team};
use zirbana_costs::prices::{Charge, Estimate, Period, Price, PriceList, Query};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, notes};
use crate::addresses::AddressFamily;
use crate::machines::digitalocean::{Gpus, PROVIDER};
use crate::{hardware::Hardware, machines::Size, quotas::Order};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct DropletSize {
    pub slug: String,
    available: bool,
    regions: Vec<String>,
    vcpus: u32,
    memory: u64,
    disk: u64,
    pub gpu_info: Option<Gpus>,
    price_hourly: f32,
    price_monthly: f32,
}

impl DropletSize {
    fn prices(&self) -> Vec<Price> {
        let dollars = |amount: f32| amount.to_string().parse::<Decimal>().ok().filter(|amount| *amount > Decimal::ZERO);
        let usage = dollars(self.price_hourly).map(|amount| Price { product: self.slug.clone(), currency: "USD".to_owned(), amount, period: Period::Hour, .. });
        let cap = usage.as_ref().zip(dollars(self.price_monthly)).filter(|(hourly, monthly)| (*monthly / hourly.amount).round() < Decimal::from(31 * 24));
        let cap = cap.map(|(hourly, amount)| Price { amount, charge: Charge::Cap, period: Period::Month, ..hourly.clone() });
        usage.into_iter().chain(cap).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let (sizes, account) = future::join(sizes(&self.client), self.client.account()).await;
        let is_locked = account.as_ref().is_ok_and(|account| account.status == "locked");
        let notes = notes([account.as_ref().err()]);
        let selected = self.location.region.as_ref();
        let sizes = sizes?;
        let offers = sizes.iter().filter(|droplet| name.is_none_or(|name| droplet.slug == name)).map(|droplet| {
            let locations = selected.map_or(droplet.regions.as_slice(), slice::from_ref).iter().map(|region| {
                let is_sold = !is_locked && droplet.available && droplet.regions.contains(region);
                Location { kind: LocationKind::Region, id: region.clone(), availability: if is_sold { Availability::Offered } else { Availability::Unavailable } }
            });
            Offer {
                provider: PROVIDER,
                name: droplet.slug.clone(),
                hardware: Hardware { gpus: droplet.gpu_info.as_ref().map_or(Some(0), |gpu| gpu.count), architectures: vec![Arch::Amd64], ..Hardware::sized(Some(droplet.vcpus), Some(droplet.memory)) },
                storage: droplet.disk.checked_mul(GIB).filter(|&bytes| bytes > 0).map(Storage::Included),
                locations: locations.collect(),
                estimate: Estimate { prices: droplet.prices(), ..Estimate::default() },
                notes: notes.clone(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let estimate = async |service: &str| Estimate::new(service, &self.client.products(Query { service, .. }, at).await, |_| true);
        Ok(match order {
            Order::Machine(size) => self.offer(size, at).await?.estimate,
            Order::Disk(disk) => estimate("volume-volumes").await.of_bytes(disk.bytes),
            Order::Snapshot => estimate("volume-volume-snapshots").await,
            Order::Image => estimate("droplet-snapshots").await,
            Order::Address(AddressFamily::Ipv4) => estimate("reserved-ips").await.warn(["a reserved address is free while a Droplet has it".to_owned()]),
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::default(),
        })
    }
}

pub(crate) async fn sizes(client: &Client) -> Result<Arc<[DropletSize]>, ProviderError> { client.cache.get("sizes", async || client.list::<DropletSize>(["sizes"], []).await.map(Arc::from)).await }
