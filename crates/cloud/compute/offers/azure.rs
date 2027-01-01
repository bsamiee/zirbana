use core::{future::ready, iter};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join3};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{NETWORK_INTERFACES, PROVIDER, Resource, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Meters, Price, PriceList, Product, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, DiskOrder, Offer, Order, Place, Storage, boot_disk};
use crate::addresses::AddressFamily;
use crate::disks::azure::STANDARD_DISK;
use crate::hardware::DiskKind;
use crate::hardware::azure::{ResourceKind, ResourceSku, Restriction, sku, skus};
use crate::machines::MachineOrder;
use crate::machines::azure::{BootImage, Interface, Launch};

// --- [TYPES] ---------------------------------------------------------------------------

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
        let terms = size.map(|size| ("armSkuName", size));
        let query = Query { service: "Virtual Machines", region: Some(region), terms: terms.as_slice() };
        let image = machine.map(|machine| machine.launch::<Launch>(PROVIDER)).transpose()?.flatten().map(|launch| launch.image.boot(self));
        let (skus, products, image) = join3(skus(self, region), self.client.products(query, at), OptionFuture::from(image)).await;
        let skus = skus?;
        let sizes = products.map(|products| Meters::by(products, |product| product.attribute("armSkuName").filter(|_| is_linux_on_demand(product)), str::to_ascii_lowercase));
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
                let listed = sizes.as_ref().map(|sizes| sizes.estimate(&sku.name, Quantity::ONE));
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
        const ADDRESS: [(&str, &str); 2] = [("productName", "IP Addresses"), ("meterName", "Standard IPv4 Static Public IP")];
        let address = self.client.price(Query { service: "Virtual Network", region: Some(self.region()?), terms: &ADDRESS }, Quantity::ONE, at);
        let addresses = counted(self, NETWORK_INTERFACES, "StandardSkuPublicIpAddresses", at);
        Ok(match order {
            Order::Disk(disk) => return disk_quote(self, disk, at).await,
            Order::Snapshot => {
                let query = Query { service: "Storage", region: Some(self.region()?), terms: &[("productName", "Standard HDD Managed Disks")] };
                let meters = self.client.meters(query, "meterName", at).await?;
                let (meter, count) = if meters.contains("ZRS Snapshots") { ("ZRS Snapshots", "ZRSSnapshotCount") } else { ("LRS Snapshots", "StandardSnapshotCount") };
                Quote::new(ready(meters.estimate(meter, Quantity::Metered)), counted(self, VIRTUAL_MACHINES, count, at))
            }
            Order::Image => Quote::new(ready(Gap::Omitted("the price list of Azure names no meter for a managed image".to_owned())), ready(None::<Quota>)),
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => Quote::new(address, addresses),
            Order::Address(AddressFamily::Ipv6(_)) => Quote::new(ready(Price::free(order)), addresses),
        })
    }
}

impl ResourceSku {
    fn storage(&self) -> Option<Storage> {
        let nvme = self.nvme_disks()?;
        self.temporary_disk().or((nvme > 0).then_some(0))?.checked_add(nvme).map(Storage::Local)
    }

    fn is_sold(&self, zone: Option<&String>) -> bool {
        let restricted = self.restrictions.iter().any(|rule| match rule {
            Restriction::Location => true,
            Restriction::Zone { scope } => zone.is_some_and(|id| scope.zones.contains(id)),
        });
        !restricted && zone.is_none_or(|id| self.location_info.iter().any(|info| info.zones.contains(id)))
    }

    fn locations(&self, region: &str, selected: Option<&String>) -> BTreeSet<Place> {
        let zones = self.location_info.iter().flat_map(|info| &info.zones).filter(|_| selected.is_none()).map(Some);
        iter::once(selected)
            .chain(zones)
            .map(|zone| {
                let availability = if self.is_sold(zone) { Availability::Offered } else { Availability::Unavailable };
                Place { location: Location { region: Some(region.to_owned()), zone: zone.cloned() }, availability, .. }
            })
            .collect()
    }

    fn fits(&self, gibibytes: u64) -> bool {
        let [least, most] = ["MinSizeGiB", "MaxSizeGiB"].map(|limit| self.capability::<u64>(limit));
        least.zip(most).is_some_and(|(least, most)| (least..=most).contains(&gibibytes))
    }
}

// --- [PRICES]

async fn disk_quote<'order>(subscription: &'order Subscription, disk: &'order DiskOrder<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
    let (region, name, gibibytes) = (subscription.region()?, disk.kind_or(STANDARD_DISK), PROVIDER.gibibytes::<u64>(disk.bytes)?);
    let unsold = || PROVIDER.refuse(name, Refusal::Unsupported("the region sells no disk of this kind and size"));
    let skus = skus(subscription, region).await?;
    let kinds = skus.iter().filter(|sku| sku.resource_type == ResourceKind::Disks && sku.name.eq_ignore_ascii_case(name) && sku.fits(gibibytes));
    let sold = kinds.filter(|sku| sku.is_sold(subscription.location().zone.as_ref()));
    let ResourceSku { name, size, tier, .. } = sold.min_by_key(|sku| sku.capability::<u64>("MaxSizeGiB")).ok_or_else(unsold)?;
    let (_, redundancy) = name.split_once('_').ok_or_else(unsold)?;
    let sized = size.ends_with(|letter: char| letter.is_ascii_digit());
    let sku = format!("{} {redundancy}", if sized { size } else { tier });
    let ultra = tier == "Ultra";
    let estimate = async move {
        let query = Query { service: "Storage", region: Some(region), terms: &[("skuName", &sku)] };
        let products = subscription.client.products(query, at).await?;
        let meters = Meters::by(products, |product| product.attribute("meterName").filter(|_| !product.has("productName", "Premium Page Blob")), str::to_ascii_lowercase);
        if sized {
            return Ok::<_, ProviderError>(meters.estimate(&format!("{sku} Disk"), Quantity::ONE));
        }
        let capacity = meters.estimate(&format!("{sku} Provisioned Capacity"), Quantity::capacity(disk.bytes));
        let [iops, throughput] = disk.rates();
        let rates = [("Provisioned IOPS", iops, 3_000), ("Provisioned Throughput (MBps)", throughput, 125)];
        let charges = rates.into_iter().filter_map(|(part, rate, included)| {
            let units = if ultra { rate } else { Some(rate.unwrap_or(0).saturating_sub(included)) };
            (units != Some(0)).then(|| meters.estimate(&format!("{sku} {part}"), units.map(|units| Quantity::Pieces(units.into()))))
        });
        Ok(iter::once(capacity).chain(charges).collect())
    };
    let pool = name.to_ascii_lowercase().trim_end_matches("_lrs").replace('_', "");
    let limits = async move {
        let usage = usage(subscription, VIRTUAL_MACHINES, at).await?;
        let count = disk.current.is_none().then(|| usage.quota(&format!("{pool}DiskCount"), Some(1)));
        let capacity = usage.find(&format!("{pool}DiskSizeInGB"), Some(disk.added_gibibytes()));
        Ok::<Partial<Quota>, ProviderError>(count.into_iter().chain(capacity).collect())
    };
    Ok(Quote::new(estimate, limits))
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
