use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::{GB, GIB, MIB};
use futures::future;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::digitalocean::skus;
use zirbana_costs::prices::{Charge, Period, Price, Product};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::digitalocean::{Gpus, PROVIDER};
use crate::quotas::Quota;
use crate::{machines, quotas};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Region {
    slug: String,
    available: bool,
    #[serde(default)]
    sizes: Vec<String>,
}

#[derive(Deserialize)]
struct Size {
    slug: String,
    available: bool,
    regions: Vec<String>,
    vcpus: u32,
    memory: u64,
    disk: u64,
    architecture: Option<String>,
    gpu_info: Option<Gpus>,
    #[serde(default)]
    disk_info: Vec<Disk>,
    price_hourly: Option<Decimal>,
    price_monthly: Option<Decimal>,
}

#[derive(Deserialize)]
struct Disk {
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<DiskSize>,
}

impl Disk {
    fn bytes(&self) -> Option<u64> {
        let capacity = self.size.as_ref()?;
        let unit = match capacity.unit.as_deref()? {
            unit if unit.eq_ignore_ascii_case("gib") => GIB,
            unit if unit.eq_ignore_ascii_case("gb") => GB,
            _ => return None,
        };
        capacity.amount?.checked_mul(unit)
    }
}

#[derive(Deserialize)]
struct DiskSize {
    unit: Option<String>,
    amount: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    async fn offers(&self, size: Option<&machines::Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let name = size.map(|size| size.name(PROVIDER)).transpose()?;
        let groups: &[&str] = match name {
            None => &["droplets", "gpu-droplet-standard", "droplet-v5"],
            Some(slug) if is_gpu(slug) => &["gpu-droplet-standard"],
            Some(slug) if v5_class(slug).is_some() => &["droplet-v5"],
            Some(_) => &["droplets"],
        };
        let (sizes, regions) = (self.client.list::<Size>(["sizes"], []), self.client.list::<Region>(["regions"], []));
        let (sizes, regions, account, listing) = future::join4(sizes, regions, self.client.account(), skus(&self.client, groups)).await;
        let is_locked = account.is_ok_and(|account| account.status == "locked");
        let regions = regions.map(|regions| regions.into_iter().map(|region| (region.slug.clone(), region)).collect::<BTreeMap<_, _>>());
        let offers = sizes?.into_iter().filter(|listed| name.is_none_or(|name| listed.slug == name)).map(|listed| {
            let (prices, price_warnings) = listing.quote(&listed.slug, |product| listed.is_priced_by(product));
            let prices = if prices.is_empty() { listed.prices() } else { prices };
            Offer { prices, price_warnings, ..listed.offer(regions.as_ref(), self.location().region.as_ref(), is_locked) }
        });
        Ok(offers.collect())
    }

    async fn quotas(&self, size: &machines::Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (kind, resource) = if is_gpu(size.name(PROVIDER)?) { ("gpus", "droplet_gpu_count") } else { ("droplets", "droplet_count") };
        Ok(vec![quotas::digitalocean::read(self, kind, resource).await])
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let group = match kind {
            None => "volume-volumes",
            Some("snapshot") => "volume-volume-snapshots",
            Some(kind) => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("DigitalOcean sells one kind of volume"))),
        };
        skus(&self.client, &[group]).await.prices()
    }
}

fn is_gpu(slug: &str) -> bool { slug.starts_with("gpu-") }

fn v5_class(slug: &str) -> Option<&'static str> {
    match slug.split_once('-')?.0 {
        "s5" => Some("Shared"),
        "g5" => Some("Dedicated"),
        _ => None,
    }
}

impl Size {
    fn is_priced_by(&self, product: &Product) -> bool {
        let Some(class) = v5_class(&self.slug) else { return product.has("size_slug", &self.slug) };
        let gibibytes = (Decimal::from(self.memory) / Decimal::from(GIB / MIB)).normalize();
        let shape = [("cpu_type", class), ("vcpu", &self.vcpus.to_string()), ("memory_gb", &gibibytes.to_string()), ("disk_gb", &self.disk.to_string())];
        !product.attributes.contains_key("size_slug") && shape.into_iter().all(|(name, value)| product.has(name, value))
    }

    fn prices(&self) -> Vec<Price> {
        let rates = [(self.price_hourly, Charge::Usage, Period::Hour), (self.price_monthly, Charge::Cap, Period::Month)];
        let stated = rates.into_iter().filter_map(|(amount, charge, period)| Some((amount.filter(|amount| *amount > Decimal::ZERO)?, charge, period)));
        stated.map(|(amount, charge, period)| Price { product: self.slug.clone(), currency: "USD".to_owned(), amount, charge, period, .. }).collect()
    }

    fn offer(&self, catalog: Result<&BTreeMap<String, Region>, &ProviderError>, selected: Option<&String>, is_locked: bool) -> Offer {
        let listed = catalog.ok();
        let sold = |region: &Region| region.sizes.contains(&self.slug);
        let everywhere = self.regions.iter().chain(listed.into_iter().flatten().filter(|(_, region)| sold(region)).map(|(slug, _)| slug));
        let ids = selected.map_or_else(|| everywhere.collect::<BTreeSet<_>>(), |region| [region].into());
        let locations = ids.into_iter().map(|id| {
            let availability = match (self.regions.contains(id), listed.map(|regions| regions.get(id))) {
                _ if is_locked || !self.available => Availability::Unavailable,
                (_, Some(Some(region))) if !region.available => Availability::Unavailable,
                (true, Some(Some(region))) if sold(region) => Availability::Offered,
                (false, Some(region)) if !region.is_some_and(sold) => Availability::Unavailable,
                _ => Availability::Unknown,
            };
            Location { kind: LocationKind::Region, id: id.clone(), availability }
        });
        let boot = self.disk_info.iter().find(|disk| matches!(disk.kind.as_deref(), Some("boot" | "local"))).map_or_else(|| self.disk.checked_mul(GIB), Disk::bytes);
        Offer {
            provider: PROVIDER,
            name: self.slug.clone(),
            hardware: Hardware {
                gpus: self.gpu_info.as_ref().map_or(Some(0), |gpu| gpu.count),
                architectures: self.architecture.as_deref().filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
                ..Hardware::sized(Some(self.vcpus), Some(self.memory))
            },
            storage: boot.filter(|&bytes| bytes > 0).map(Storage::Included),
            locations: locations.collect(),
            warnings: catalog.err().map(ToString::to_string).into_iter().collect(),
            ..
        }
    }
}
