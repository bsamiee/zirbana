use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::{self, OptionFuture, join_all};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{Resource, ResourceType, Subscription, VIRTUAL_MACHINES, location_name};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, BootVolume, Catalog, Location, LocationKind, Offer, Storage, boot_volume, listed, unpriced};
use crate::addresses::AddressFamily;
use crate::disks::azure::STANDARD_DISK;
use crate::hardware::DiskKind;
use crate::hardware::azure::{ResourceKind, ResourceSku, Restriction, sku, skus};
use crate::machines::Size;
use crate::machines::azure::{Image, Launch, PROVIDER};
use crate::quotas::azure::{SNAPSHOTS, snapshot_redundancy};
use crate::quotas::{DiskOrder, MachineOrder, Order};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGES: ResourceType = ResourceType { name: "images", ..VIRTUAL_MACHINES };
const IMAGE_VERSIONS: ResourceType = ResourceType { name: "galleries/images/versions", version: "2025-12-03", ..VIRTUAL_MACHINES };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct BootImage {
    bytes: Option<NonZero<u64>>,
    kind: Option<String>,
    is_sold: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageProperties {
    storage_profile: Option<ImageStorage>,
}

#[derive(Deserialize)]
struct ImageStorage {
    #[serde(rename = "osDisk", alias = "osDiskImage")]
    disk: Option<ImageDisk>,
}

#[derive(Default, Deserialize)]
struct ImageDisk {
    #[serde(rename = "diskSizeGB", alias = "sizeInGB")]
    gibibytes: Option<u64>,
    #[serde(rename = "storageAccountType")]
    kind: Option<String>,
}

impl ResourceSku {
    fn storage(&self) -> Option<Storage> {
        let nvme = self.nvme_disks()?;
        self.temporary_disk().or((nvme > 0).then_some(0))?.checked_add(nvme).map(Storage::Local)
    }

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

    fn is_sold(&self, region: &str, zone: Option<&String>) -> bool { self.locations(region, zone).iter().any(|location| location.availability == Availability::Offered) }

    fn fits(&self, gibibytes: u64) -> bool {
        let [least, most] = ["MinSizeGiB", "MaxSizeGiB"].map(|limit| self.capability::<u64>(limit));
        least.zip(most).is_some_and(|(least, most)| (least..=most).contains(&gibibytes))
    }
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

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> {
        const LICENSED: &str = "Azure bills the license of a commercial system in the image, such as Red Hat or SUSE Linux, beside this price";
        const SOLD: &str = "the publisher of the image bills its software beside the machine, at a price the list leaves out";
        let offer = listed(self, machine.size, at);
        let Some(Launch { image, .. }) = machine.launch() else { return offer.await };
        let (offer, image) = future::join(offer, boot_image(self, image)).await;
        let offer = offer?;
        Ok(match image {
            Ok(BootImage { is_sold: true, .. }) => Offer { estimate: offer.estimate.omit([SOLD.to_owned()]), ..offer },
            _ => Offer { notes: offer.notes.into_iter().chain([LICENSED.to_owned()]).collect(), ..offer },
        })
    }

    async fn boot_disk(&self, machine: &MachineOrder<'_>) -> Result<Option<BootVolume>, ProviderError> {
        const UNDECIDED: Refusal = Refusal::Unsupported("Azure picks its kind for a size without premium storage. Give it one to know its price");
        let is_stated = machine.boot.bytes.is_some() && machine.boot.kind.is_some();
        let image = machine.launch::<Launch>().filter(|_| !is_stated).map(|launch| boot_image(self, &launch.image));
        let image = OptionFuture::from(image).await.transpose()?.unwrap_or_default();
        let kind = match (machine.boot.kind, image.kind) {
            (Some(kind), _) => kind.clone(),
            (None, Some(name)) => DiskKind { name, .. },
            (None, None) => {
                let has_premium_storage = sku(self, self.region()?, machine.size.name(PROVIDER)?).await?.has_premium_storage();
                has_premium_storage.then(|| DiskKind { name: "Premium_LRS".to_owned(), .. }).ok_or_else(|| PROVIDER.refuse("the boot disk", UNDECIDED))?
            }
        };
        boot_volume(PROVIDER, machine.boot.bytes.or(image.bytes), Some(kind))
    }

    async fn has_public_address(&self, machine: &MachineOrder<'_>) -> Result<bool, ProviderError> {
        Ok(machine.launch::<Launch>().is_some_and(|launch| !launch.private && launch.network_interface.is_none()))
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let region = location_name(self.region()?);
        let metered = async |service: &str, meter: &str, families: &[&str]| {
            let products = self.client.products(Query { service, region: Some(&region), terms: &[("meterName", meter)] }, at).await;
            Estimate::new(meter, &products, |product| product.attribute("productName").is_some_and(|name| families.iter().any(|family| name.ends_with(family))))
        };
        Ok(match order {
            Order::Server(machine) => self.offer(machine, at).await?.estimate,
            Order::Disk(disk) => {
                let parts = join_all(disk_meters(self, &region, &disk).await?.into_iter().filter(|(_, count)| *count != Some(0)).map(async |(meter, count)| match count {
                    Some(count) => metered("Storage", &meter, &["Managed Disks", "Premium SSD v2", "Ultra Disks"]).await.of_bytes(disk.bytes).times(count.into()),
                    None => Estimate { omissions: vec![format!("the order leaves out how much it takes of {meter}, which is billed too")], .. },
                }));
                parts.await.into_iter().sum()
            }
            Order::Snapshot => metered("Storage", &format!("{} Snapshots", snapshot_redundancy(self, &region, at).await?), &[SNAPSHOTS]).await,
            Order::Image => unpriced(PROVIDER, order, "the price list names no meter for a managed image"),
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => metered("Virtual Network", "Standard IPv4 Static Public IP", &["IP Addresses"]).await,
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::free(&order.to_string()),
        })
    }
}

// --- [PRICES]

async fn disk_meters(subscription: &Subscription, region: &str, disk: &DiskOrder<'_>) -> Result<Vec<(String, Option<u64>)>, ProviderError> {
    let (name, gibibytes) = (disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()), PROVIDER.gibibytes::<u64>(disk.bytes)?);
    let unsold = || PROVIDER.refuse(name, Refusal::Unsupported("the region sells no disk of this kind and size"));
    let skus = skus(subscription, region).await?;
    let kinds = skus.iter().filter(|sku| sku.resource_type == ResourceKind::Disks && sku.name.eq_ignore_ascii_case(name) && sku.fits(gibibytes));
    let sold = kinds.filter(|sku| sku.is_sold(region, subscription.location().zone.as_ref()));
    let ResourceSku { name, size, tier, .. } = sold.min_by_key(|sku| sku.capability::<u64>("MaxSizeGiB")).ok_or_else(unsold)?;
    let (_, redundancy) = name.split_once('_').ok_or_else(unsold)?;
    if size.ends_with(|letter: char| letter.is_ascii_digit()) {
        return Ok(vec![(format!("{size} {redundancy} Disk"), Some(1))]);
    }
    let billed = |rate: fn(&DiskKind) -> Option<NonZero<u32>>, included: u64| {
        let stated = disk.kind.and_then(rate).map(|rate| NonZero::<u64>::from(rate).get());
        if tier == "Ultra" { stated } else { Some(stated.unwrap_or(included).saturating_sub(included)) }
    };
    let parts = [("Capacity", Some(1)), ("IOPS", billed(|kind| kind.iops, 3_000)), ("Throughput (MBps)", billed(|kind| kind.throughput, 125))];
    Ok(parts.map(|(part, count)| (format!("{tier} {redundancy} Provisioned {part}"), count)).into())
}

fn is_linux_on_demand(product: &Product) -> bool {
    let names = |attribute: &str, words: [&str; 2]| product.attribute(attribute).is_some_and(|name| words.into_iter().any(|word| name.contains(word)));
    !names("productName", [" Win", "Cloud"]) && !names("skuName", [" Spot", " Low Priority"])
}

// --- [IMAGES]

async fn boot_image(subscription: &Subscription, image: &Image) -> Result<BootImage, ProviderError> {
    let read = async || {
        let source = image.source(subscription).await?;
        let is_sold = source.as_ref().is_some_and(|source| source.plan.is_some());
        let Image::Id(id) = image else {
            let bytes = source.and_then(|source| source.os_disk_image?.size_in_bytes);
            return Ok(BootImage { bytes: bytes.and_then(|bytes| NonZero::new(bytes / GIB * GIB)), kind: None, is_sold });
        };
        let owner = id.split('/').nth(2).map_or_else(|| subscription.clone(), |owner| Subscription { id: owner.to_owned(), ..subscription.clone() });
        let Some(url) = [IMAGES, IMAGE_VERSIONS].into_iter().find_map(|kind| owner.url(kind, id).ok()) else { return Ok(BootImage { is_sold, ..BootImage::default() }) };
        let disk = subscription.client.find::<Resource<ImageProperties>>(&url).await?.and_then(|image| image.properties?.storage_profile?.disk).unwrap_or_default();
        Ok(BootImage { bytes: disk.gibibytes.and_then(|gibibytes| NonZero::new(gibibytes.checked_mul(GIB)?)), kind: disk.kind, is_sold })
    };
    subscription.client.cache.get(&format!("{image:?}"), read).await
}
