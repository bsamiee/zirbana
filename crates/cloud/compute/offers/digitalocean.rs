use core::slice;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use oci_spec::image::Arch;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Location, ProviderError, Scope};
use zirbana_costs::prices::{Estimate, Price, PriceList, Query};
use zirbana_costs::rates::{Currency, Period, Rate};

use super::{Availability, Catalog, MachineOrder, Offer, Order, Place, Storage, notes};
use crate::addresses::AddressFamily;
use crate::hardware::Hardware;
use crate::machines::digitalocean::{DropletSize, PROVIDER, sizes};

// --- [TYPES] ---------------------------------------------------------------------------

impl DropletSize {
    fn price(&self) -> Option<Price> {
        let [hourly, monthly] = [self.price_hourly, self.price_monthly].map(|amount| Some(amount).filter(|amount| *amount > Decimal::ZERO));
        let rate = Rate::new(hourly?, Currency::USD, Period::Hour).ok()?;
        Some(Price { product: self.slug.clone(), charge: monthly.map_or(Ok(rate), |cap| rate.capped(cap)).ok()?.into() })
    }
}

#[serde_as]
#[derive(Deserialize)]
struct Limit {
    resource: String,
    #[serde(rename = "limit")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    allowed: u64,
}

#[derive(Deserialize)]
struct Volume {
    size_gigabytes: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let (sizes, account) = future::join(sizes(&self.client), self.client.account()).await;
        let is_locked = account.as_ref().is_ok_and(|account| account.status == "locked");
        let notes = notes([account.as_ref().err()]);
        let selected = self.location.region.as_ref();
        let sizes = sizes?;
        let offers = sizes.iter().filter(|droplet| name.is_none_or(|name| droplet.slug == name)).map(|droplet| {
            let locations = selected.map_or(droplet.regions.as_slice(), slice::from_ref).iter().map(|region| {
                let is_sold = !is_locked && droplet.available && droplet.regions.contains(region);
                Place { location: Location { region: Some(region.clone()), zone: None }, availability: if is_sold { Availability::Offered } else { Availability::Unavailable }, .. }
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

    async fn estimate(&self, order: &Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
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

    async fn quotas(&self, order: &Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (account, limits, demands) = future::join3(self.account(), limits(&self.client), demands(&self.client, order)).await;
        let (limits, demands) = (limits?, demands?);
        let scope = QuotaScope { provider: PROVIDER, account: account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, order))?, region: None };
        let quota = |(resource, used, required): (&str, u64, u64)| {
            let limit = limits.iter().find(|limit| limit.resource == resource).map(|limit| limit.allowed);
            scope.quota(resource, Some(used), limit, Some(required), at)
        };
        Ok(demands.into_iter().map(quota).collect())
    }
}

async fn limits(client: &Client) -> Result<Arc<[Limit]>, ProviderError> { client.cache.get("limits", async || client.list::<Limit>(["account", "resource_limits"], []).await.map(Arc::from)).await }

async fn demands(client: &Client, order: &Order<'_>) -> Result<Vec<(&'static str, u64, u64)>, ProviderError> {
    let (resource, collection, kind) = match order {
        Order::Server(machine) => {
            let (name, sizes) = (machine.size.name(PROVIDER)?, sizes(client).await?);
            let has_gpus = sizes.iter().any(|droplet| droplet.slug == name && droplet.gpu_info.is_some());
            if has_gpus { ("droplet_gpu_count", "droplets", Some("gpus")) } else { ("droplet_count", "droplets", Some("droplets")) }
        }
        Order::Address(AddressFamily::Ipv4) => ("floating_ip_count", "reserved_ips", None),
        Order::Address(AddressFamily::Ipv6(_)) => ("floating_ip_reserved_ipv6_count", "reserved_ipv6", None),
        Order::Disk(disk) => {
            let volumes = client.list::<Volume>(["volumes"], []).await?;
            let gibibytes = volumes.iter().map(|volume| volume.size_gigabytes).sum::<u64>();
            let count = disk.current.is_none().then_some(("volume_count", volumes.len() as u64, 1));
            return Ok(count.into_iter().chain([("volume_global_capacity_bytes", gibibytes.saturating_mul(GIB), disk.added_gibibytes().saturating_mul(GIB))]).collect());
        }
        Order::Snapshot | Order::Image | Order::PublicAddress => return Ok(Vec::new()),
    };
    let query = kind.map(|kind| ("type", kind)).into_iter().chain([("per_page", "1")]).collect::<Vec<_>>();
    let total = client.send(client.request(Method::GET, [collection])?.query(&query)).await?.total;
    total.map(|total| vec![(resource, total, 1)]).ok_or_else(|| ProviderError::incomplete(PROVIDER, collection))
}
