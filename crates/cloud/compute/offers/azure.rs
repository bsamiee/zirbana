use core::future::ready;
use core::iter;
use core::num::NonZero;
use core::str::FromStr;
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
use zirbana_costs::prices::azure::on_demand;
use zirbana_costs::prices::{Listing, Price, Product};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::azure::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const STANDARD_DISK: &str = "Standard_LRS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ResourceSku {
    name: String,
    resource_type: String,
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

    fn storage(&self) -> Option<Storage> {
        let (scsi, nvme) = (self.capability::<u64>("MaxResourceVolumeMB")?, self.optional("NvmeDiskSizeInMiB")?);
        scsi.checked_add(nvme)?.checked_mul(MIB).map(Storage::Local)
    }

    fn locations(&self, region: &str, selected: Option<&String>) -> BTreeSet<Location> {
        let refused = self.restrictions.iter().filter_map(|rule| if let Restriction::Zone { scope } = rule { Some(&scope.zones) } else { None }).flatten().collect::<BTreeSet<_>>();
        let is_open = !self.restrictions.iter().any(|rule| matches!(rule, Restriction::Location));
        let zones = self.location_info.iter().flat_map(|info| &info.zones).collect::<BTreeSet<_>>();
        let place = |kind, id: &str, is_sold: bool| Location { kind, id: id.to_owned(), availability: if is_open && is_sold { Availability::Offered } else { Availability::Unavailable } };
        let zone = |id: &String| place(LocationKind::Zone { region: Some(region.to_owned()) }, id, zones.contains(id) && !refused.contains(id));
        match selected {
            Some(id) => [zone(id)].into(),
            None => iter::once(place(LocationKind::Region, region, true)).chain(zones.iter().copied().map(zone)).collect(),
        }
    }

    fn value(&self, name: &str) -> Option<&str> { self.capabilities.iter().find(|held| held.name == name)?.value.as_deref() }

    fn capability<T: FromStr>(&self, name: &str) -> Option<T> { self.value(name)?.parse().ok() }

    fn optional<T: FromStr + Default>(&self, name: &str) -> Option<T> { self.value(name).map_or_else(|| Some(T::default()), |value| value.parse().ok()) }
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
        let (sold, listing) = future::join(skus(self, &region), on_demand("Virtual Machines", &region, size.map(|size| ("armSkuName", size)), at)).await;
        let listing = Listing { products: listing.products.into_iter().filter(is_linux_on_demand).collect(), ..listing };
        let sold = sold?;
        let asked = sold.iter().filter(|sku| size.is_none_or(|size| sku.name.eq_ignore_ascii_case(size)));
        let offers = asked.map(|sku| {
            let (prices, price_warnings) = listing.quote(&sku.name, |product| product.has("armSkuName", &sku.name));
            let locations = sku.locations(&region, self.location().zone.as_ref());
            Offer { provider: PROVIDER, name: sku.name.clone(), hardware: sku.hardware(), storage: sku.storage(), locations, prices, price_warnings, .. }
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, bytes: NonZero<u64>, at: Timestamp) -> Result<Vec<Price>, ProviderError> {
        match disk_meter(kind.unwrap_or(STANDARD_DISK), PROVIDER.gibibytes(bytes)?) {
            Some((product, meter)) => {
                let listing = on_demand("Storage", &location_name(self.region()?), Some(("productName", product)), at).await;
                Listing { products: listing.products.into_iter().filter(|sold| sold.has("meterName", &meter)).collect(), ..listing }.prices()
            }
            None => Ok(Vec::new()),
        }
    }
}

fn disk_meter(kind: &str, gibibytes: u64) -> Option<(&'static str, String)> {
    let (family, redundancy) = kind.split_once('_')?;
    let tier = |product, letter: char, least: u64| {
        let step = gibibytes.max(least).checked_next_power_of_two()?.ilog2() - 2;
        let tiers = [1, 2, 3, 4, 6, 10, 15, 20, 30, 40, 50, 60, 70, 80];
        tiers.get(usize::try_from(step).ok()?).map(|tier| (product, format!("{letter}{tier} {redundancy} Disk")))
    };
    match family.to_ascii_lowercase().as_str() {
        "premium" => tier("Premium SSD Managed Disks", 'P', 4),
        "standardssd" => tier("Standard SSD Managed Disks", 'E', 4),
        "standard" => tier("Standard HDD Managed Disks", 'S', 32),
        "premiumv2" => Some(("Azure Premium SSD v2", format!("Premium {redundancy} Provisioned Capacity"))),
        _ => None,
    }
}

fn is_linux_on_demand(product: &Product) -> bool {
    let names = |attribute: &str, words: [&str; 2]| product.attributes.get(attribute).is_some_and(|name| words.into_iter().any(|word| name.contains(word)));
    !names("productName", [" Win", "Cloud"]) && !names("skuName", [" Spot", " Low Priority"])
}

pub(crate) fn location_name(region: &str) -> String { region.replace(' ', "").to_ascii_lowercase() }

async fn skus(subscription: &Subscription, region: &str) -> Result<Arc<[ResourceSku]>, ProviderError> {
    let region = location_name(region);
    let read = async || {
        let mut url = subscription.resource_url(["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
        url.query_pairs_mut().append_pair("$filter", &format!("location eq '{region}'"));
        let listed = subscription.client.list::<ResourceSku>(url).try_filter(|sku| ready(sku.resource_type.eq_ignore_ascii_case("virtualMachines")));
        listed.try_collect::<Vec<_>>().await.map(Arc::<[_]>::from)
    };
    subscription.client.cached(&format!("{}/{region}", subscription.id.to_ascii_lowercase()), read).await
}

pub(crate) async fn sku(subscription: &Subscription, region: &str, size: &str) -> Result<ResourceSku, ProviderError> {
    let sold = skus(subscription, region).await?;
    sold.iter().find(|sku| sku.name.eq_ignore_ascii_case(size)).cloned().ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such VM size")))
}
