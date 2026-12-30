use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, InstanceStorageInfo, LocationType, ProductCodeValues, VolumeType};
use bytesize::GB;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join4};
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::aws::ec2::filter;
use zirbana_accounts::aws::{Account, items, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, BootVolume, Catalog, Location, LocationKind, Offer, Storage, boot_volume, listed, notes};
use crate::addresses::AddressFamily;
use crate::hardware::aws::{boot_image, hardware, instance_type, root_bytes, sells_on_demand};
use crate::machines::Size;
use crate::machines::aws::{Launch, PROVIDER, performance};
use crate::quotas::aws::subnet;
use crate::quotas::{DiskOrder, MachineOrder, Order};

// --- [VALUES] --------------------------------------------------------------------------

const LINUX: &str = "RunInstances";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let size = size.map(|size| size.name(PROVIDER)).transpose()?;
        let types = async {
            match size {
                Some(size) => instance_type(self, region, size).await.map(|spec| spec.into_iter().collect()),
                None => items(client.describe_instance_types().max_results(100).into_paginator().items().send(), "list the EC2 instance types").try_collect::<Vec<_>>().await,
            }
        };
        let filters = size.map(|size| vec![filter("instance-type", size)]);
        let offerings = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filters).max_results(1000).into_paginator().items().send();
        let offerings = items(offerings, "list the zones that offer EC2 instance types").try_collect::<Vec<_>>();
        let (types, offerings, zones, products) = join4(types, offerings, zones(self), servers(self, size, LINUX, at)).await;
        let (types, notes) = (types?, notes([offerings.as_ref().err(), zones.as_ref().err()]));
        let sales = offerings.as_ref().ok().map(|rows| rows.iter().filter_map(|row| Some((row.instance_type()?, row.location()?))).collect::<BTreeSet<_>>());
        let within = |id: &str, availability| Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: id.to_owned(), availability };
        let location = |zone: &AvailabilityZone| Some(within(zone.zone_id()?, availability(zone)));
        let places = match (&zones, self.location().zone.as_deref()) {
            (Err(_), _) => vec![Location { kind: LocationKind::Region, id: region.to_owned(), availability: Availability::Unknown }],
            (Ok(zones), None) => zones.iter().filter(|zone| zone.network_border_group() == Some(region)).filter_map(location).collect(),
            (Ok(zones), Some(name)) => vec![find_zone(zones, name).and_then(location).unwrap_or_else(|| within(name, Availability::Unavailable))],
        };
        let offers = types.iter().filter_map(|spec| {
            let kind = spec.instance_type()?;
            let is_sold = sells_on_demand(spec);
            let locations = places.iter().map(|place| {
                let availability = match &sales {
                    None if is_sold => place.availability.max(Availability::Unknown),
                    Some(sales) if is_sold && (place.kind == LocationKind::Region || sales.contains(&(kind, place.id.as_str()))) => place.availability,
                    _ => Availability::Unavailable,
                };
                Location { availability, ..place.clone() }
            });
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations.collect(),
                estimate: Estimate::new(kind.as_str(), &products, |product| product.has("instanceType", kind.as_str())),
                notes: notes.clone(),
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> {
        let offer = listed(self, machine.size, at);
        let Some(Launch { image, .. }) = machine.launch() else { return offer.await };
        let (offer, estimate) = join(offer, launched(self, machine.size.name(PROVIDER)?, image, at)).await;
        Ok(Offer { estimate: estimate.unwrap_or_else(|error| Estimate::unknown(&error)), ..offer? })
    }

    async fn boot_disk(&self, machine: &MachineOrder<'_>) -> Result<Option<BootVolume>, ProviderError> {
        let bytes = match (machine.boot.bytes, machine.launch::<Launch>()) {
            (None, Some(Launch { image, .. })) => root_bytes(&boot_image(self, image).await?).and_then(NonZero::new),
            (bytes, _) => bytes,
        };
        boot_volume(PROVIDER, bytes, machine.boot.kind.cloned())
    }

    async fn has_public_address(&self, machine: &MachineOrder<'_>) -> Result<bool, ProviderError> {
        const UNDECIDED: Refusal = Refusal::Unsupported("its subnet decides about one, and no subnet is known. Set `public_ip` to know the price");
        match machine.launch::<Launch>() {
            None => Ok(false),
            Some(Launch { public_ip: Some(is_public), .. }) => Ok(*is_public),
            Some(_) => subnet(self, machine).await?.map(|subnet| subnet.map_public_ip_on_launch() == Some(true)).ok_or_else(|| PROVIDER.refuse("the public address", UNDECIDED)),
        }
    }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let estimate = async |service: &str, terms: &[(&str, &str)], usage: &str| {
            let is_usage = |product: &Product| product.attribute("usagetype").is_some_and(|kind| kind.ends_with(usage));
            Estimate::new(&order.to_string(), &products(self, service, terms, at).await, is_usage)
        };
        Ok(match order {
            Order::Server(machine) => self.offer(machine, at).await?.estimate,
            Order::Disk(disk) => volume(self, &disk, at).await,
            Order::Snapshot | Order::Image => estimate("AmazonEC2", &[("productFamily", "Storage Snapshot")], "EBS:SnapshotUsage").await,
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => estimate("AmazonVPC", &[("group", "VPCPublicIPv4Address")], "PublicIPv4:InUseAddress").await,
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::free(&order.to_string()),
        })
    }
}

// --- [PRICES]

async fn servers(account: &Account, size: Option<&str>, operation: &str, at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
    let terms = [("marketoption", "OnDemand"), ("tenancy", "Shared"), ("capacitystatus", "Used"), ("operation", operation)];
    products(account, "AmazonEC2", &terms.into_iter().chain(size.map(|size| ("instanceType", size))).collect::<Vec<_>>(), at).await
}

async fn launched(account: &Account, size: &str, image: &str, at: Timestamp) -> Result<Estimate, ProviderError> {
    let image = boot_image(account, image).await?;
    let is_sold = image.product_codes().iter().any(|code| code.product_code_type() == Some(&ProductCodeValues::Marketplace));
    let software = is_sold.then(|| format!("AWS Marketplace bills {} beside the machine, at a price its seller states", image.name().unwrap_or("the image")));
    let estimate = Estimate::new(size, &servers(account, Some(size), image.usage_operation().unwrap_or(LINUX), at).await, |_| true);
    Ok(estimate.omit(software))
}

async fn volume(account: &Account, disk: &DiskOrder<'_>, at: Timestamp) -> Estimate {
    let (kind, iops, throughput) = performance(disk.kind);
    let listed = async |family: &str| products(account, "AmazonEC2", &[("productFamily", family), ("volumeApiName", kind.as_str()), ("ebsAzConfiguration", "single-az")], at).await;
    let storage = listed("Storage").await;
    let capacity = Estimate::new(kind.as_str(), &storage, |product| product.has("group", "EBS Storage"));
    let is_consumed = |product: &Product| product.attribute("usagetype").is_some_and(|usage| usage.contains("VolumeConsumedUsage"));
    if storage.is_ok_and(|products| products.iter().any(is_consumed)) {
        return capacity.omit([format!("{kind} is billed for the data it stores and for all its IOPS and throughput, so its size gives no total")]);
    }
    let unstated = (iops.is_none() && matches!(kind, VolumeType::Io1 | VolumeType::Io2)).then(|| format!("{kind} is billed for its IOPS too, and the order states none"));
    let [free_iops, free_throughput] = if kind == VolumeType::Gp3 { [3_000, 125] } else { [0, 0] };
    let billed = |rate: Option<i32>, free: u64| rate.and_then(|rate| u64::try_from(rate).ok()?.checked_sub(free)).filter(|&units| units > 0);
    let operations = billed(iops, free_iops).map(async |iops| tiered(&format!("IOPS of {kind}"), &listed("System Operation").await, iops));
    let transfer = billed(throughput, free_throughput)
        .map(async |mebibytes| Estimate::new(&format!("throughput of {kind}"), &listed("Provisioned Throughput").await, |_| true).times(Decimal::from(mebibytes) / Decimal::from(1_024)));
    let (operations, transfer) = join(OptionFuture::from(operations), OptionFuture::from(transfer)).await;
    iter::once(capacity.of_bytes(disk.bytes).omit(unstated)).chain(operations).chain(transfer).sum()
}

fn tiered(subject: &str, list: &Result<Arc<[Product]>, ProviderError>, iops: u64) -> Estimate {
    const FIRST: (&str, u64) = ("EBS IOPS", 0);
    const FURTHER: [(&str, u64); 2] = [("EBS IOPS Tier 2", 32_000), ("EBS IOPS Tier 3", 64_000)];
    let is_sold = |(group, _): &(&str, u64)| list.as_ref().is_ok_and(|products| products.iter().any(|product| product.has("group", group)));
    let tiers = iter::once(FIRST).chain(FURTHER.into_iter().filter(is_sold)).filter(|&(_, start)| start < iops).collect::<Vec<_>>();
    let ends = tiers.iter().skip(1).map(|&(_, start)| start).chain([iops]);
    let parts = tiers.iter().zip(ends).map(|(&(group, start), end)| Estimate::new(subject, list, |product| product.has("group", group)).times((end - start).into()));
    parts.sum()
}

async fn products(account: &Account, service: &str, terms: &[(&str, &str)], at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
    let group = match account.location().zone.as_deref() {
        None => account.region()?.to_owned(),
        Some(name) => find_zone(&zones(account).await?, name).and_then(AvailabilityZone::network_border_group).map(str::to_owned).ok_or_else(|| {
            const UNPLACED: &str =
                "its prices follow from its network border group, and the region has no zone of this name. Name one that `aws ec2 describe-availability-zones --all-availability-zones` lists";
            PROVIDER.refuse(name, Refusal::Unsupported(UNPLACED))
        })?,
    };
    account.products(Query { service, region: Some(&group), terms }, at).await
}

// --- [LOCATIONS]

async fn zones(account: &Account) -> Result<Arc<[AvailabilityZone]>, ProviderError> {
    let read = async || {
        let answer = Client::new(account.config()).describe_availability_zones().all_availability_zones(true).send().await;
        answer.map(|answer| answer.availability_zones.unwrap_or_default().into()).map_err(read_error("read the zones of the region"))
    };
    account.cache.get("zones", read).await
}

fn find_zone<'zones>(zones: &'zones [AvailabilityZone], name: &str) -> Option<&'zones AvailabilityZone> { zones.iter().find(|zone| [zone.zone_id(), zone.zone_name()].contains(&Some(name))) }

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}
