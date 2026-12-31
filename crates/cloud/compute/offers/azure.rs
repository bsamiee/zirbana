use core::{future::ready, iter};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join_all, join3};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{NETWORK_INTERFACES, PROVIDER, Resource, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Price, PriceList, Product, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, DiskOrder, Offer, Order, Place, Storage, boot_disk};
use crate::addresses::AddressFamily;
use crate::disks::azure::STANDARD_DISK;
use crate::hardware::DiskKind;
use crate::hardware::azure::{ResourceKind, ResourceSku, Restriction, sku, skus};
use crate::machines::MachineOrder;
use crate::machines::azure::{BootImage, Interface, Launch};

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
    async fn offers(&self, machine: Option<&MachineOrder>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        const LICENSED: &str = "Azure bills the license of a commercial system in the image, such as Red Hat or SUSE Linux, beside this price";
        const SOLD: &str = "the publisher of the image bills its software beside the machine, at a price the list leaves out";
        let (size, region) = (machine.map(|machine| machine.size.name(PROVIDER)).transpose()?, self.region()?);
        let terms = size.map(|size| ("armSkuName", size)).into_iter().collect::<Vec<_>>();
        let query = Query { service: "Virtual Machines", region: Some(region), terms: &terms };
        let image = machine.map(|machine| machine.launch::<Launch>(PROVIDER)).transpose()?.flatten().map(|launch| launch.image.boot(self));
        let (skus, products, image) = join3(skus(self, region), self.client.products(query, at), OptionFuture::from(image)).await;
        let skus = skus?;
        let (sold, licensed) = match &image {
            None => (None, None),
            Some(Ok(BootImage { plan: Some(_), .. })) => (Some(Gap::Omitted(SOLD.to_owned())), None),
            Some(Ok(BootImage { plan: None, .. })) => (None, Some(LICENSED.to_owned())),
            Some(Err(unread)) => (Some(Gap::from(unread)), None),
        };
        let selected = skus.iter().filter(|sku| sku.resource_type == ResourceKind::VirtualMachines && size.is_none_or(|size| sku.name.eq_ignore_ascii_case(size)));
        let offers = selected.map(|sku| Offer {
            provider: PROVIDER,
            name: sku.name.clone(),
            hardware: sku.hardware(),
            storage: sku.storage(),
            locations: sku.locations(region, self.location().zone.as_ref()),
            estimate: {
                let listed = products.as_ref().map(|products| {
                    let sizes = products.iter().filter(|product| product.has("armSkuName", &sku.name) && is_linux_on_demand(product));
                    Partial::of(&sku.name, sizes, Quantity::ONE)
                });
                [Partial::<Price>::from(listed), sold.clone().into()].into_iter().collect()
            },
            notes: licensed.iter().cloned().collect(),
            ..
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder) -> Vec<Result<Order<'static>, ProviderError>> {
        const UNDECIDED: Refusal = Refusal::Unsupported("Azure picks its kind for a size without premium storage. Give it one to know its price");
        let (MachineOrder { boot, .. }, launch) = (machine, || machine.launch::<Launch>(PROVIDER));
        let disk = async {
            let image = launch()?.filter(|_| boot.bytes.is_none() || boot.kind.is_none()).map(|launch| launch.image.boot(self));
            let image = OptionFuture::from(image).await.transpose()?.unwrap_or_default();
            let kind = match boot.kind.clone().or_else(|| image.kind.map(|name| DiskKind { name, .. })) {
                Some(kind) => kind,
                None => {
                    let has_premium_storage = sku(self, self.region()?, machine.size.name(PROVIDER)?).await?.has_premium_storage();
                    has_premium_storage.then(|| DiskKind { name: "Premium_LRS".to_owned(), .. }).ok_or_else(|| PROVIDER.refuse("the boot disk", UNDECIDED))?
                }
            };
            boot_disk(PROVIDER, boot.bytes.or(image.bytes), Some(kind))
        };
        let address = launch().ok().flatten().filter(|launch| launch.interface == Interface::New { public_ip: true }).map(|_| Ok(Order::PublicAddress));
        iter::once(disk.await).chain(address).collect()
    }

    async fn quotas(&self, machine: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let region = self.region()?;
        let (sku, usage) = join(sku(self, region, machine.size.name(PROVIDER)?), usage(self, VIRTUAL_MACHINES, at)).await;
        let (sku, usage) = (sku?, usage?);
        let cores = sku.cores().map(u64::from);
        let family = async {
            let family = sku.family.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, &sku.name))?;
            let url = self.provider_url(ResourceType { namespace: "Microsoft.ComputeLimit", version: "2026-07-31", ..VIRTUAL_MACHINES }, ["locations", region, "vmFamilies", family])?;
            let has_categories = usage.limits.keys().any(|name| name.ends_with("Category"));
            let group = OptionFuture::from(has_categories.then(|| self.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
            usage.quota(group.and_then(|group| group.properties.category).as_deref().unwrap_or(family), cores)
        };
        Ok([usage.quota("virtualMachines", Some(1)), usage.quota("cores", cores), family.await].into_iter().collect())
    }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        let address = meter(self, "Virtual Network", "Standard IPv4 Static Public IP".to_owned(), &["IP Addresses"], Quantity::ONE, at);
        let addresses = counted(self, NETWORK_INTERFACES, "StandardSkuPublicIpAddresses", at);
        Ok(match order {
            Order::Disk(disk) => Quote::new(disk_price(self, disk_meters(self, disk).await?, at), disk_limits(self, disk, at)),
            Order::Snapshot => {
                let terms = [("productName", SNAPSHOTS), ("meterName", "ZRS Snapshots")];
                let zonal = self.client.products(Query { service: "Storage", region: Some(self.region()?), terms: &terms }, at).await?;
                let (redundancy, count) = if zonal.is_empty() { ("LRS", "StandardSnapshotCount") } else { ("ZRS", "ZRSSnapshotCount") };
                Quote::new(meter(self, "Storage", format!("{redundancy} Snapshots"), &[SNAPSHOTS], Quantity::Metered, at), counted(self, VIRTUAL_MACHINES, count, at))
            }
            Order::Image => Quote::new(ready(Gap::Omitted("the price list of Azure names no meter for a managed image".to_owned())), ready(None::<Quota>)),
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => Quote::new(address, addresses),
            Order::Address(AddressFamily::Ipv6(_)) => Quote::new(ready(Price::free(order)), addresses),
        })
    }
}

// --- [PRICES]

async fn meter(subscription: &Subscription, service: &str, name: String, families: &[&str], quantity: Quantity, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let products = subscription.client.products(Query { service, region: Some(subscription.region()?), terms: &[("meterName", name.as_str())] }, at).await?;
    let is_of_family = |product: &&Product| product.attribute("productName").is_some_and(|product| families.iter().any(|family| product.ends_with(family)));
    Ok(Partial::of(&name, products.iter().filter(is_of_family), quantity))
}

async fn disk_price(subscription: &Subscription, meters: Vec<(String, Option<Quantity>)>, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let parts = meters.into_iter().map(async |(name, quantity)| match quantity {
        Some(quantity) => meter(subscription, "Storage", name, &["Managed Disks", "Premium SSD v2", "Ultra Disks"], quantity, at).await,
        None => Ok(Gap::Omitted(format!("the order leaves out how much it takes of {name}, which is billed too")).into()),
    });
    Ok(join_all(parts).await.into_iter().collect())
}

async fn disk_meters(subscription: &Subscription, disk: &DiskOrder<'_>) -> Result<Vec<(String, Option<Quantity>)>, ProviderError> {
    let (region, name, gibibytes) = (subscription.region()?, disk.kind_or(STANDARD_DISK), PROVIDER.gibibytes::<u64>(disk.bytes)?);
    let unsold = || PROVIDER.refuse(name, Refusal::Unsupported("the region sells no disk of this kind and size"));
    let skus = skus(subscription, region).await?;
    let kinds = skus.iter().filter(|sku| sku.resource_type == ResourceKind::Disks && sku.name.eq_ignore_ascii_case(name) && sku.fits(gibibytes));
    let sold = kinds.filter(|sku| sku.is_sold(region, subscription.location().zone.as_ref()));
    let ResourceSku { name, size, tier, .. } = sold.min_by_key(|sku| sku.capability::<u64>("MaxSizeGiB")).ok_or_else(unsold)?;
    let (_, redundancy) = name.split_once('_').ok_or_else(unsold)?;
    if size.ends_with(|letter: char| letter.is_ascii_digit()) {
        return Ok(vec![(format!("{size} {redundancy} Disk"), Some(Quantity::ONE))]);
    }
    let [iops, throughput] = disk.rates();
    let billed = |rate: Option<u64>, included: u64| if tier == "Ultra" { rate } else { Some(rate.unwrap_or(0).saturating_sub(included)) };
    let rates = [("IOPS", billed(iops, 3_000)), ("Throughput (MBps)", billed(throughput, 125))].into_iter().filter(|(_, count)| *count != Some(0));
    let rates = rates.map(|(part, count)| (part, count.map(|count| Quantity::Pieces(count.into()))));
    let parts = iter::once(("Capacity", Some(Quantity::capacity(disk.bytes)))).chain(rates);
    Ok(parts.map(|(part, quantity)| (format!("{tier} {redundancy} Provisioned {part}"), quantity)).collect())
}

fn is_linux_on_demand(product: &Product) -> bool {
    let names = |attribute: &str, words: [&str; 2]| product.attribute(attribute).is_some_and(|name| words.into_iter().any(|word| name.contains(word)));
    !names("productName", [" Win", "Cloud"]) && !names("skuName", [" Spot", " Low Priority"])
}

// --- [LIMITS]

async fn usage(subscription: &Subscription, kind: ResourceType, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
    let region = subscription.region()?;
    let url = subscription.provider_url(kind, ["locations", region, "usages"])?;
    let limits = subscription.client.rows(url).map_ok(|Listed { name, current_value, limit }| (name.value, ServiceLimit { value: Some(limit), used: Some(current_value) }));
    let scope = QuotaScope { provider: PROVIDER, account: subscription.id.clone(), region: Some(region.to_owned()) };
    Ok(ServiceLimits { scope, limits: Arc::new(limits.try_collect().await?), observed })
}

async fn counted(subscription: &Subscription, kind: ResourceType, name: &str, at: Timestamp) -> Result<Quota, ProviderError> { usage(subscription, kind, at).await?.quota(name, Some(1)) }

async fn disk_limits(subscription: &Subscription, disk: &DiskOrder<'_>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let usage = usage(subscription, VIRTUAL_MACHINES, at).await?;
    let kind = disk.kind_or(STANDARD_DISK).to_ascii_lowercase();
    let pool = kind.trim_end_matches("_lrs").replace('_', "");
    let count = disk.current.is_none().then(|| usage.quota(&format!("{pool}DiskCount"), Some(1)));
    Ok(count.into_iter().chain(usage.find(&format!("{pool}DiskSizeInGB"), Some(disk.added_gibibytes()))).collect())
}
