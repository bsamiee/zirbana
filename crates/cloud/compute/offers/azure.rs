use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join_all, join3};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, Resource, Subscription};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, Catalog, DiskOrder, MachineOrder, Offer, Order, Place, Storage, boot_disk};
use crate::addresses::AddressFamily;
use crate::disks::azure::STANDARD_DISK;
use crate::hardware::DiskKind;
use crate::hardware::azure::{ResourceKind, ResourceSku, Restriction, sku, skus};
use crate::machines::Size;
use crate::machines::azure::{BootImage, Launch, PROVIDER};
use crate::quotas::{Limit, Usage};

// --- [VALUES] --------------------------------------------------------------------------

const SNAPSHOTS: &str = "Standard HDD Managed Disks";

// --- [TYPES] ---------------------------------------------------------------------------

impl ResourceSku {
    fn storage(&self) -> Option<Storage> {
        let nvme = self.nvme_disks()?;
        self.temporary_disk().or((nvme > 0).then_some(0))?.checked_add(nvme).map(Storage::Local)
    }

    fn locations(&self, region: &str, selected: Option<&String>) -> BTreeSet<Place> {
        let restricted = self.restrictions.iter().filter_map(|rule| if let Restriction::Zone { scope } = rule { Some(&scope.zones) } else { None }).flatten().collect::<BTreeSet<_>>();
        let is_open = !self.restrictions.iter().any(|rule| matches!(rule, Restriction::Location));
        let zones = self.location_info.iter().flat_map(|info| &info.zones).collect::<BTreeSet<_>>();
        let place = |zone: Option<&String>, is_sold: bool| {
            let availability = if is_open && is_sold { Availability::Offered } else { Availability::Unavailable };
            Place { location: Location { region: Some(region.to_owned()), zone: zone.cloned() }, availability, .. }
        };
        let zone = |id: &String| place(Some(id), zones.contains(id) && !restricted.contains(id));
        match selected {
            Some(id) => [zone(id)].into(),
            None => iter::once(place(None, true)).chain(zones.iter().copied().map(zone)).collect(),
        }
    }

    fn is_sold(&self, region: &str, zone: Option<&String>) -> bool { self.locations(region, zone).iter().any(|place| place.availability == Availability::Offered) }

    fn fits(&self, gibibytes: u64) -> bool {
        let [least, most] = ["MinSizeGiB", "MaxSizeGiB"].map(|limit| self.capability::<u64>(limit));
        least.zip(most).is_some_and(|(least, most)| (least..=most).contains(&gibibytes))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
enum Redundancy {
    #[display("LRS")]
    Local,
    #[display("ZRS")]
    Zone,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    name: Name,
    current_value: u64,
    limit: u64,
}

#[derive(Deserialize)]
struct Name {
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct VmFamily {
    category: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        const LICENSED: &str = "Azure bills the license of a commercial system in the image, such as Red Hat or SUSE Linux, beside this price";
        const SOLD: &str = "the publisher of the image bills its software beside the machine, at a price the list leaves out";
        let (size, region) = (machine.map(|machine| machine.size.name(PROVIDER)).transpose()?, self.region()?);
        let terms = size.map(|size| ("armSkuName", size)).into_iter().collect::<Vec<_>>();
        let query = Query { service: "Virtual Machines", region: Some(region), terms: &terms };
        let image = machine.and_then(MachineOrder::launch::<Launch>).map(|launch| launch.image.boot(self));
        let (skus, products, image) = join3(skus(self, region), self.client.products(query, at), OptionFuture::from(image)).await;
        let skus = skus?;
        let (sold, licensed) = match &image {
            None => (None, None),
            Some(Ok(BootImage { plan: Some(_), .. })) => (Some(SOLD.to_owned()), None),
            Some(_) => (None, Some(LICENSED.to_owned())),
        };
        let selected = skus.iter().filter(|sku| sku.resource_type == ResourceKind::VirtualMachines && size.is_none_or(|size| sku.name.eq_ignore_ascii_case(size)));
        let offers = selected.map(|sku| Offer {
            provider: PROVIDER,
            name: sku.name.clone(),
            hardware: sku.hardware(),
            storage: sku.storage(),
            locations: sku.locations(region, self.location().zone.as_ref()),
            estimate: Estimate::new(&sku.name, &products, |product| product.has("armSkuName", &sku.name) && is_linux_on_demand(product)).omit(sold.clone()),
            notes: licensed.iter().cloned().collect(),
            ..
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder<'_>) -> Vec<Result<Order<'static>, ProviderError>> {
        const UNDECIDED: Refusal = Refusal::Unsupported("Azure picks its kind for a size without premium storage. Give it one to know its price");
        let (boot, launch) = (machine.boot, machine.launch::<Launch>());
        let disk = async {
            let image = launch.filter(|_| boot.bytes.is_none() || boot.kind.is_none()).map(|launch| launch.image.boot(self));
            let image = OptionFuture::from(image).await.transpose()?.unwrap_or_default();
            let kind = match boot.kind.cloned().or_else(|| image.kind.map(|name| DiskKind { name, .. })) {
                Some(kind) => kind,
                None => {
                    let has_premium_storage = sku(self, self.region()?, machine.size.name(PROVIDER)?).await?.has_premium_storage();
                    has_premium_storage.then(|| DiskKind { name: "Premium_LRS".to_owned(), .. }).ok_or_else(|| PROVIDER.refuse("the boot disk", UNDECIDED))?
                }
            };
            boot_disk(PROVIDER, boot.bytes.or(image.bytes), Some(kind))
        };
        let address = launch.filter(|launch| !launch.private && launch.network_interface.is_none()).map(|_| Ok(Order::PublicAddress));
        iter::once(disk.await).chain(address).collect()
    }

    async fn estimate(&self, order: &Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let region = self.region()?;
        let metered = async |service: &str, meter: &str, families: &[&str]| {
            let products = self.client.products(Query { service, region: Some(region), terms: &[("meterName", meter)] }, at).await;
            Estimate::new(meter, &products, |product| product.attribute("productName").is_some_and(|name| families.iter().any(|family| name.ends_with(family))))
        };
        Ok(match order {
            Order::Server(machine) => self.offer(machine, at).await?.estimate,
            Order::Disk(disk) => {
                let parts = join_all(disk_meters(self, region, disk).await?.into_iter().filter(|(_, count)| *count != Some(0)).map(async |(meter, count)| match count {
                    Some(count) => metered("Storage", &meter, &["Managed Disks", "Premium SSD v2", "Ultra Disks"]).await.of_bytes(disk.bytes).times(count.into()),
                    None => Gap::Omitted(format!("the order leaves out how much it takes of {meter}, which is billed too")).into(),
                }));
                parts.await.into_iter().sum()
            }
            Order::Snapshot => metered("Storage", &format!("{} Snapshots", snapshot_redundancy(self, region, at).await?), &[SNAPSHOTS]).await,
            Order::Image => Gap::Omitted("the price list of Azure names no meter for a managed image".to_owned()).into(),
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => metered("Virtual Network", "Standard IPv4 Static Public IP", &["IP Addresses"]).await,
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::free(&order.to_string()),
        })
    }

    async fn quotas(&self, order: &Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let region = self.region()?;
        let compute = usage(self, ("Microsoft.Compute", COMPUTE_API), region, at);
        Ok(match order {
            Order::Server(machine) => server_quotas(self, region, machine.size, compute).await?,
            Order::Disk(disk) => {
                let usage = compute.await?;
                let kind = disk.kind_or(STANDARD_DISK).to_ascii_lowercase();
                let pool = kind.trim_end_matches("_lrs").replace('_', "");
                let count = disk.current.is_none().then(|| usage.quota(&format!("{pool}DiskCount"), Some(1)));
                count.into_iter().chain(usage.find(&format!("{pool}DiskSizeInGB"), Some(disk.added_gibibytes()))).collect()
            }
            Order::Snapshot => {
                let (usage, redundancy) = join(compute, snapshot_redundancy(self, region, at)).await;
                let count = match redundancy? {
                    Redundancy::Local => "StandardSnapshotCount",
                    Redundancy::Zone => "ZRSSnapshotCount",
                };
                vec![usage?.quota(count, Some(1))]
            }
            Order::Image => Vec::new(),
            Order::PublicAddress | Order::Address(_) => vec![usage(self, ("Microsoft.Network", NETWORK_API), region, at).await?.quota("StandardSkuPublicIpAddresses", Some(1))],
        })
    }
}

// --- [PRICES]

async fn disk_meters(subscription: &Subscription, region: &str, disk: &DiskOrder<'_>) -> Result<Vec<(String, Option<u64>)>, ProviderError> {
    let (name, gibibytes) = (disk.kind_or(STANDARD_DISK), PROVIDER.gibibytes::<u64>(disk.bytes)?);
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
        let stated = disk.kind.as_ref().and_then(rate).map(|rate| NonZero::<u64>::from(rate).get());
        if tier == "Ultra" { stated } else { Some(stated.unwrap_or(included).saturating_sub(included)) }
    };
    let parts = [("Capacity", Some(1)), ("IOPS", billed(|kind| kind.iops, 3_000)), ("Throughput (MBps)", billed(|kind| kind.throughput, 125))];
    Ok(parts.map(|(part, count)| (format!("{tier} {redundancy} Provisioned {part}"), count)).into())
}

fn is_linux_on_demand(product: &Product) -> bool {
    let names = |attribute: &str, words: [&str; 2]| product.attribute(attribute).is_some_and(|name| words.into_iter().any(|word| name.contains(word)));
    !names("productName", [" Win", "Cloud"]) && !names("skuName", [" Spot", " Low Priority"])
}

async fn snapshot_redundancy(subscription: &Subscription, region: &str, at: Timestamp) -> Result<Redundancy, ProviderError> {
    let terms = [("productName", SNAPSHOTS), ("meterName", "ZRS Snapshots")];
    let zonal = subscription.client.products(Query { service: "Storage", region: Some(region), terms: &terms }, at).await?;
    Ok(if zonal.is_empty() { Redundancy::Local } else { Redundancy::Zone })
}

// --- [LIMITS]

async fn usage(subscription: &Subscription, (namespace, version): (&str, &str), region: &str, observed: Timestamp) -> Result<Usage, ProviderError> {
    let url = subscription.resource_url(["providers", namespace, "locations", region, "usages"], version)?;
    let limits = subscription.client.rows(url).map_ok(|Listed { name, current_value, limit }| Limit { name: name.value, used: Some(current_value), most: Some(limit) });
    let scope = QuotaScope { provider: PROVIDER, account: subscription.id.clone(), region: Some(region.to_owned()) };
    Ok(Usage { scope, limits: limits.try_collect().await?, observed })
}

async fn server_quotas(subscription: &Subscription, region: &str, size: &Size, usage: impl Future<Output = Result<Usage, ProviderError>>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (sku, usage) = join(sku(subscription, region, size.name(PROVIDER)?), usage).await;
    let (sku, usage) = (sku?, usage?);
    let cores = sku.cores().map(u64::from);
    let family = async {
        let family = sku.family.ok_or_else(|| ProviderError::incomplete(PROVIDER, size))?;
        let url = subscription.resource_url(["providers", "Microsoft.ComputeLimit", "locations", region, "vmFamilies", &family], "2026-07-31")?;
        let has_categories = usage.limits.iter().any(|limit| limit.name.ends_with("Category"));
        let group = OptionFuture::from(has_categories.then(|| subscription.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
        usage.quota(&group.and_then(|group| group.properties?.category).unwrap_or(family), cores)
    };
    Ok(vec![usage.quota("virtualMachines", Some(1)), usage.quota("cores", cores), family.await])
}
