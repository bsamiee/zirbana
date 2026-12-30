use core::slice;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use zirbana_accounts::{ProviderError, digitalocean::Team};
use zirbana_costs::prices::{Charge, Estimate, Price, PriceList, Query, Usage};
use zirbana_costs::rates::{Currency, Period};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, notes};
use crate::addresses::AddressFamily;
use crate::hardware::Hardware;
use crate::machines::Size;
use crate::machines::digitalocean::{DropletSize, PROVIDER, sizes};
use crate::quotas::Order;

// --- [TYPES] ---------------------------------------------------------------------------

impl DropletSize {
    fn price(&self) -> Option<Price> {
        Some(self.price_hourly).filter(|amount| *amount > Decimal::ZERO).map(|amount| {
            let monthly_cap = Some(self.price_monthly).filter(|cap| *cap > Decimal::ZERO && cap / amount < Decimal::from(29 * 24));
            Price { product: self.slug.clone(), currency: Currency::USD, charge: Charge::Usage(Usage { amount, period: Period::Hour, monthly_cap, .. }) }
        })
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
                estimate: droplet.price().map_or_default(Estimate::from),
                notes: notes.clone(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let estimate = async |service: &str| Estimate::new(service, &self.client.products(Query { service, .. }, at).await, |_| true);
        Ok(match order {
            Order::Server(machine) => self.offer(machine, at).await?.estimate,
            Order::Disk(disk) => estimate("volume-volumes").await.of_bytes(disk.bytes),
            Order::Snapshot => estimate("volume-volume-snapshots").await,
            Order::Image => estimate("droplet-snapshots").await,
            Order::Address(AddressFamily::Ipv4) => estimate("reserved-ips").await,
            Order::PublicAddress | Order::Address(AddressFamily::Ipv6(_)) => Estimate::free(&order.to_string()),
        })
    }
}
