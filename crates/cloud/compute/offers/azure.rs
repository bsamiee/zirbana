use core::future::ready;
use core::num::NonZero;
use core::{iter, str::FromStr};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::{GIB, MIB};
use futures::{TryStreamExt, future};
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, beside_capacity, boot_order};
use crate::addresses::AddressFamily;
use crate::disks::DiskKind;
use crate::hardware::{Hardware, architecture};
use crate::machines::azure::PROVIDER;
use crate::machines::{BootDisk, Size};
use crate::quotas::Order;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const STANDARD_DISK: &str = "Standard_LRS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ResourceSku {
    name: String,
    resource_type: ResourceKind,
    tier: String,
    size: String,
    pub family: Option<String>,
    location_info: Vec<Zones>,
    restrictions: Vec<Restriction>,
    capabilities: Vec<Capability>,
}

impl ResourceSku {
    pub(crate) fn cores(&self) -> Option<u32> { self.capability("vCPUs").map(NonZero::get) }

    pub(crate) fn hardware(&self) -> Hardware {
        let memory = self.capability::<Decimal>("MemoryGB").and_then(|gibibytes| gibibytes.checked_mul(GIB.into())?.to_u64());
        Hardware {
            vcpus: self.capability("vCPUsAvailable").map(NonZero::get).or_else(|| self.cores()),
            memory_bytes: memory.filter(|&bytes| bytes > 0),
            gpus: self.optional("GPUs"),
            architectures: self.value("CpuArchitectureType").map(architecture).into_iter().collect(),
            ..Hardware::default()
        }
    }

    pub(crate) fn temporary_disk(&self) -> Option<u64> { self.capability::<u64>("MaxResourceVolumeMB")?.checked_mul(MIB) }

    pub(crate) fn nvme_disks(&self) -> Option<u64> { self.optional::<u64>("NvmeDiskSizeInMiB")?.checked_mul(MIB) }

    pub(crate) fn storage(&self) -> Option<Storage> { self.temporary_disk()?.checked_add(self.nvme_disks()?).map(Storage::Local) }

    fn locations(&self, region: &str, selected: Option<&String>) -> BTreeSet<Location> {
        let restricted = self.restrictions.iter().filter_map(|rule| if let Restriction::Zone { scope } = rule { Some(&scope.zones) } else { None }).flatten().collect::<BTreeSet<_>>();
        let is_open = !self.restrictions.iter().any(|rule| matches!(rule, Restriction::Location));
        let zones = self.location_info.iter().flat_map(|info| &info.zones).collect::<BTreeSet<_>>();
        let place = |kind, id: &str, is_sold: bool| Location { kind, id: id.to_owned(), availability: if is_open && is_sold { Availability::Offered } else { Availability::Unavailable } };
        let zone = |id: &String| place(LocationKind::Zone { region: Some(region.to_owned()) }, id, zones.contains(id) && !restricted.contains(id));
        match selected {
            Some(id) => [zone(id)].into(),
            None => iter::once(place(LocationKind::Region, region, true)).chain(zones.iter().copied().map(zone)).collect(),
        }
    }

    fn holds(&self, gibibytes: u64) -> bool {
        let [least, most] = ["MinSizeGiB", "MaxSizeGiB"].map(|limit| self.capability::<u64>(limit));
        least.zip(most).is_some_and(|(least, most)| (least..=most).contains(&gibibytes))
    }

    fn capacity_meter(&self) -> Option<String> {
        let (_, redundancy) = self.name.split_once('_')?;
        let is_tiered = self.size.ends_with(|letter: char| letter.is_ascii_digit());
        Some(if is_tiered { format!("{} {redundancy} Disk", self.size) } else { format!("{} {redundancy} Provisioned Capacity", self.tier) })
    }

    fn value(&self, name: &str) -> Option<&str> { self.capabilities.iter().find(|capability| capability.name == name)?.value.as_deref() }

    fn capability<T: FromStr>(&self, name: &str) -> Option<T> { self.value(name)?.parse().ok() }

    fn optional<T: FromStr + Default>(&self, name: &str) -> Option<T> { self.value(name).map_or_else(|| Some(T::default()), |value| value.parse().ok()) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ResourceKind {
    VirtualMachines,
    Disks,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Zones {
    zones: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(tag = "type")]
enum Restriction {
    Zone {
        #[serde(rename = "restrictionInfo")]
        scope: Zones,
    },
    #[serde(other)]
    Location,
}

#[derive(Clone, Deserialize)]
struct Capability {
    name: String,
    value: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (size, region) = (size.map(|size| size.name(PROVIDER)).transpose()?, location_name(self.region()?));
        let terms = size.map(|size| ("armSkuName", size)).into_iter().collect::<Vec<_>>();
        let query = Query { service: "Virtual Machines", region: Some(&region), terms: &terms };
        let (skus, products) = future::join(skus(self, &region), self.client.products(query, at)).await;
        let skus = skus?;
        let selected = skus.iter().filter(|sku| sku.resource_type == ResourceKind::VirtualMachines && size.is_none_or(|size| sku.name.eq_ignore_ascii_case(size)));
        let offers = selected.map(|sku| {
            let estimate = Estimate::new(&sku.name, &products, |product| product.has("armSkuName", &sku.name) && is_linux_on_demand(product));
            Offer { provider: PROVIDER, name: sku.name.clone(), hardware: sku.hardware(), storage: sku.storage(), locations: sku.locations(&region, self.location().zone.as_ref()), estimate, .. }
        });
        Ok(offers.collect())
    }

    fn boot_disk<'order>(&self, boot: BootDisk<'order>) -> Option<Result<Order<'order>, &'static str>> {
        let kind = boot.kind.ok_or("Azure picks the kind of the boot disk, so its price is known once the order states one");
        Some(boot_order(boot).and_then(|order| kind.map(|_| order)))
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let region = location_name(self.region()?);
        let estimate = async |service: &str, meter: &str, families: &[&str]| {
            let products = self.client.products(Query { service, region: Some(&region), terms: &[("meterName", meter)] }, at).await;
            Estimate::new(meter, &products, |product| product.attribute("productName").is_some_and(|name| families.iter().any(|family| name.ends_with(family))))
        };
        Ok(match order {
            Order::Machine(size) => self.offer(size, at).await?.estimate,
            Order::Disk(disk) => {
                let (name, gibibytes) = (disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()), PROVIDER.gibibytes(disk.bytes)?);
                let unsold = || PROVIDER.refuse(name, Refusal::Unsupported("the region sells no disk of this kind and size"));
                let skus = skus(self, &region).await?;
                let kinds = skus.iter().filter(|sku| sku.resource_type == ResourceKind::Disks && sku.name.eq_ignore_ascii_case(name) && sku.holds(gibibytes));
                let sold = kinds.filter(|sku| sku.locations(&region, self.location().zone.as_ref()).iter().any(|location| location.availability == Availability::Offered));
                let size = sold.min_by_key(|sku| sku.capability::<u64>("MaxSizeGiB")).ok_or_else(unsold)?;
                let capacity = estimate("Storage", &size.capacity_meter().ok_or_else(unsold)?, &["Managed Disks", "Premium SSD v2", "Ultra Disks"]).await;
                capacity.of_bytes(disk.bytes).warn(beside_capacity(size.tier == "Ultra" || disk.kind.is_some_and(DiskKind::has_rates)))
            }
            Order::Snapshot => estimate("Storage", "LRS Snapshots", &["Standard HDD Managed Disks"]).await,
            Order::Address(AddressFamily::Ipv4) => estimate("Virtual Network", "Standard IPv4 Static Public IP", &["IP Addresses"]).await,
            Order::Image | Order::Address(AddressFamily::Ipv6(_)) => Estimate::default(),
        })
    }
}

fn is_linux_on_demand(product: &Product) -> bool {
    let names = |attribute: &str, words: [&str; 2]| product.attribute(attribute).is_some_and(|name| words.into_iter().any(|word| name.contains(word)));
    !names("productName", [" Win", "Cloud"]) && !names("skuName", [" Spot", " Low Priority"])
}

pub(crate) fn location_name(region: &str) -> String { region.replace(' ', "").to_ascii_lowercase() }

async fn skus(subscription: &Subscription, region: &str) -> Result<Arc<[ResourceSku]>, ProviderError> {
    let region = location_name(region);
    let read = async || {
        let mut url = subscription.resource_url(["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
        url.query_pairs_mut().append_pair("$filter", &format!("location eq '{region}'"));
        let skus = subscription.client.list::<ResourceSku>(url).try_filter(|sku| ready(sku.resource_type != ResourceKind::Other));
        skus.try_collect::<Vec<_>>().await.map(Arc::<[_]>::from)
    };
    subscription.client.cache.get(&format!("{}/{region}", subscription.id.to_ascii_lowercase()), read).await
}

pub(crate) async fn sku(subscription: &Subscription, region: &str, size: &str) -> Result<ResourceSku, ProviderError> {
    let skus = skus(subscription, region).await?;
    skus.iter().find(|sku| sku.name.eq_ignore_ascii_case(size)).cloned().ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such VM size")))
}
