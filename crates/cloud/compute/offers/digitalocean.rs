use core::{future::ready, slice};
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::join;
use jiff::Timestamp;
use oci_spec::image::Arch;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::{Account, PROVIDER, Team};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Scope};
use zirbana_costs::prices::{Charge, Price, PriceList, Quantity, Query};
use zirbana_costs::rates::{Cost, Currency, Period, Rate};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, DiskOrder, Offer, Order, Place, Storage};
use crate::addresses::AddressFamily;
use crate::hardware::Hardware;
use crate::machines::MachineOrder;
use crate::machines::digitalocean::{DropletSize, sizes};

// --- [TYPES] ---------------------------------------------------------------------------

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
    async fn offers(&self, machine: Option<&MachineOrder>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let (sizes, account) = join(sizes(&self.client), self.client.get::<Account>(["account"], &[])).await;
        let is_locked = account.as_ref().is_ok_and(|account| account.status == "locked");
        let gaps = account.as_ref().err().map(Gap::from).into_iter().collect::<Vec<_>>();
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
                estimate: droplet.price().into(),
                gaps: gaps.clone(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn quotas(&self, machine: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let (name, sizes) = (machine.size.name(PROVIDER)?, sizes(&self.client).await?);
        let has_gpus = sizes.iter().any(|droplet| droplet.slug == name && droplet.gpu_info.is_some());
        let (resource, kind) = if has_gpus { ("droplet_gpu_count", "gpus") } else { ("droplet_count", "droplets") };
        counted(self, resource, "droplets", &[("type", kind)], at).await.map(Partial::from)
    }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        let (free, unlimited) = (ready(Price::free(order)), ready(None::<Quota>));
        Ok(match order {
            Order::Disk(disk) => Quote::new(priced(self, "volume-volumes", Quantity::capacity(disk.bytes), at), volume_limits(self, disk, at)),
            Order::Snapshot => Quote::new(priced(self, "volume-volume-snapshots", Quantity::Metered, at), unlimited),
            Order::Image => Quote::new(priced(self, "droplet-snapshots", Quantity::Metered, at), unlimited),
            Order::PublicAddress => Quote::new(free, unlimited),
            Order::Address(AddressFamily::Ipv4) => Quote::new(priced(self, "reserved-ips", Quantity::ONE, at), counted(self, "floating_ip_count", "reserved_ips", &[], at)),
            Order::Address(AddressFamily::Ipv6(_)) => Quote::new(free, counted(self, "floating_ip_reserved_ipv6_count", "reserved_ipv6", &[], at)),
        })
    }
}

// --- [PRICES]

impl DropletSize {
    fn price(&self) -> Result<Price, Gap> {
        let [hourly, monthly] = [self.price_hourly, self.price_monthly].map(|amount| Some(amount).filter(|amount| *amount > Decimal::ZERO));
        let amount = hourly.ok_or_else(|| Gap::Omitted(format!("DigitalOcean states no price for {}", self.slug)))?;
        let cost = monthly.into_iter().fold(Cost::from(Rate { amount, currency: Currency::USD, per: Period::Hour }), Cost::capped);
        Ok(Price { product: self.slug.clone(), charge: Charge::Usage { cost } })
    }
}

async fn priced(team: &Team, service: &str, quantity: Quantity, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    Ok(Partial::of(service, team.products(Query { service, .. }, at).await?.iter(), quantity))
}

// --- [LIMITS]

async fn limits(team: &Team, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
    let read = async || {
        let limits = team.client.list::<Limit>(["account", "resource_limits"], []).await?;
        Ok::<_, ProviderError>(Arc::new(limits.into_iter().map(|Limit { resource, allowed }| (resource, ServiceLimit { value: Some(allowed), .. })).collect::<BTreeMap<_, _>>()))
    };
    let (account, limits) = join(team.account(), team.client.cache.get("limits", read)).await;
    let account = account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the account"))?;
    Ok(ServiceLimits { scope: QuotaScope { provider: PROVIDER, account, region: None }, limits: limits?, observed })
}

async fn counted(team: &Team, resource: &str, collection: &str, kind: &[(&str, &str)], at: Timestamp) -> Result<Quota, ProviderError> {
    let query = kind.iter().copied().chain([("per_page", "1")]).collect::<Vec<_>>();
    let counting = async { team.client.send(team.client.request(Method::GET, [collection])?.query(&query)).await?.total.ok_or_else(|| ProviderError::incomplete(PROVIDER, collection)) };
    let (limits, total) = join(limits(team, at), counting).await;
    limits?.count(resource, None, Some(total?), Some(1))
}

async fn volume_limits(team: &Team, disk: &DiskOrder<'_>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let (limits, volumes) = join(limits(team, at), team.client.list::<Volume>(["volumes"], [])).await;
    let (limits, volumes) = (limits?, volumes?);
    let bytes = |gibibytes: u64| Some(gibibytes.saturating_mul(GIB));
    let count = disk.current.is_none().then(|| limits.count("volume_count", None, Some(volumes.len() as u64), Some(1)));
    let capacity = limits.count("volume_global_capacity_bytes", None, bytes(volumes.iter().map(|volume| volume.size_gigabytes).sum()), bytes(disk.added_gibibytes()));
    Ok(count.into_iter().chain([capacity]).collect())
}
