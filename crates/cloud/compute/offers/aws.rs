use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, GpuInfo, InstanceStorageInfo, InstanceType, InstanceTypeInfo, LocationType, MemoryInfo, ProcessorInfo,
    UsageClassType, VCpuInfo,
};
use bytesize::GB;
use futures::TryStreamExt;
use futures::future::{join_all, join4};
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, items, read_error};
use zirbana_accounts::ec2::filter;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, beside_capacity, boot_order, notes};
use crate::addresses::AddressFamily;
use crate::disks::DiskKind;
use crate::hardware::{Hardware, architecture};
use crate::machines::aws::{PROVIDER, performance};
use crate::machines::{BootDisk, Size};
use crate::quotas::Order;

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
        let terms = [("marketoption", "OnDemand"), ("tenancy", "Shared"), ("capacitystatus", "Used"), ("operatingSystem", "Linux"), ("preInstalledSw", "NA"), ("licenseModel", "No License required")];
        let terms = terms.into_iter().chain(size.map(|size| ("instanceType", size))).collect::<Vec<_>>();
        let (types, offerings, zones, products) = join4(types, offerings, zones(self), products(self, "AmazonEC2", &terms, at)).await;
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

    fn boot_disk<'order>(&self, boot: BootDisk<'order>) -> Option<Result<Order<'order>, &'static str>> { Some(boot_order(boot)) }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let estimate = async |service: &str, terms: &[(&str, &str)], usage: &str| {
            let is_usage = |product: &Product| product.attribute("usagetype").is_some_and(|kind| kind.ends_with(usage));
            Estimate::new(&order.to_string(), &products(self, service, terms, at).await, is_usage)
        };
        Ok(match order {
            Order::Machine(size) => self.offer(size, at).await?.estimate,
            Order::Disk(disk) => {
                let (kind, ..) = performance(disk.kind);
                let terms = [("productFamily", "Storage"), ("volumeApiName", kind.as_str()), ("ebsAzConfiguration", "single-az")];
                estimate("AmazonEC2", &terms, "").await.of_bytes(disk.bytes).warn(beside_capacity(disk.kind.is_some_and(DiskKind::has_rates)))
            }
            Order::Snapshot | Order::Image => estimate("AmazonEC2", &[("productFamily", "Storage Snapshot")], "EBS:SnapshotUsage").await,
            Order::Address(AddressFamily::Ipv4) => estimate("AmazonVPC", &[("group", "VPCPublicIPv4Address")], "PublicIPv4:InUseAddress").await,
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::default(),
        })
    }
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

// --- [SPECIFICATIONS]

pub(crate) async fn instance_type(account: &Account, region: &str, name: &str) -> Result<Option<InstanceTypeInfo>, ProviderError> {
    let read = async || {
        let client = Client::new(&account.at(&zirbana_accounts::Location { region: Some(region.to_owned()), zone: None }));
        Ok(instance_types(&client, vec![name.into()]).await?.into_values().next())
    };
    account.cache.get(&format!("{region}/{name}"), read).await
}

pub(crate) async fn instance_types(client: &Client, names: Vec<InstanceType>) -> Result<BTreeMap<String, InstanceTypeInfo>, ProviderError> {
    let batches = names.chunks(100).map(async |batch| client.describe_instance_types().set_instance_types(Some(batch.to_vec())).include_unsupported_in_region(true).send().await);
    let answers = join_all(batches).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(read_error("describe the EC2 instance types"))?;
    Ok(answers.into_iter().flat_map(|answer| answer.instance_types.unwrap_or_default()).filter_map(|spec| Some((spec.instance_type()?.as_str().to_owned(), spec))).collect())
}

pub(crate) fn sells_on_demand(spec: &InstanceTypeInfo) -> bool {
    let is_mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    spec.supported_in_region() != Some(false) && !is_mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand)
}

pub(crate) fn hardware(spec: &InstanceTypeInfo) -> Hardware {
    Hardware {
        gpus: spec.gpu_info().into_iter().flat_map(GpuInfo::gpus).try_fold(0_u32, |total, gpu| total.checked_add(gpu.logical_gpu_count().or(gpu.count())?.try_into().ok()?)),
        architectures: spec.processor_info().into_iter().flat_map(ProcessorInfo::supported_architectures).map(|arch| architecture(arch.as_str())).collect(),
        ..Hardware::sized(spec.v_cpu_info().and_then(VCpuInfo::default_v_cpus), spec.memory_info().and_then(MemoryInfo::size_in_mib))
    }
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
