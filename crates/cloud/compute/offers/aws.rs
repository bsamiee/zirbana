use core::num::NonZero;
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
use zirbana_costs::prices::aws::on_demand;
use zirbana_costs::prices::{Listing, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, notes};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let size = size.map(|size| size.name(PROVIDER)).transpose()?;
        let types = async {
            match size {
                Some(size) => instance_type(self, region, size).await.map(|found| found.into_iter().collect()),
                None => items(client.describe_instance_types().max_results(100).into_paginator().items().send(), "list the EC2 instance types").try_collect::<Vec<_>>().await,
            }
        };
        let filters = size.map(|size| vec![filter("instance-type", size)]);
        let offered = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filters).max_results(1000).into_paginator().items().send();
        let offered = items(offered, "list the zones that offer EC2 instance types").try_collect::<Vec<_>>();
        let terms = [("marketoption", "OnDemand"), ("tenancy", "Shared"), ("capacitystatus", "Used"), ("operatingSystem", "Linux"), ("preInstalledSw", "NA"), ("licenseModel", "No License required")];
        let terms = terms.into_iter().chain(size.map(|size| ("instanceType", size))).collect::<Vec<_>>();
        let (types, offered, zones, listing) = join4(types, offered, zones(self), listing(self, &terms)).await;
        let (types, notes) = (types?, notes([offered.as_ref().err(), zones.as_ref().err()]));
        let sold = offered.as_ref().ok().map(|rows| rows.iter().filter_map(|row| Some((row.instance_type()?, row.location()?))).collect::<BTreeSet<_>>());
        let within = |id: &str, availability| Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: id.to_owned(), availability };
        let placed = |zone: &AvailabilityZone| Some(within(zone.zone_id()?, availability(zone)));
        let known = match (&zones, self.location().zone.as_deref()) {
            (Err(_), _) => vec![Location { kind: LocationKind::Region, id: region.to_owned(), availability: Availability::Unknown }],
            (Ok(zones), None) => zones.iter().filter(|zone| zone.network_border_group() == Some(region)).filter_map(placed).collect(),
            (Ok(zones), Some(name)) => vec![named(zones, name).and_then(placed).unwrap_or_else(|| within(name, Availability::Unavailable))],
        };
        let offers = types.iter().filter_map(|spec| {
            let kind = spec.instance_type()?;
            let is_sold = sells_on_demand(spec);
            let locations = known.iter().map(|place| {
                let availability = match &sold {
                    None if is_sold => place.availability.max(Availability::Unknown),
                    Some(sold) if is_sold && (place.kind == LocationKind::Region || sold.contains(&(kind, place.id.as_str()))) => place.availability,
                    _ => Availability::Unavailable,
                };
                Location { availability, ..place.clone() }
            });
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            let (prices, price_warnings) = listing.quote(kind.as_str(), |product| product.has("instanceType", kind.as_str()));
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations.collect(),
                prices,
                notes: notes.clone(),
                price_warnings,
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: NonZero<u64>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        listing(self, &[("productFamily", "Storage"), ("volumeApiName", kind.unwrap_or("gp3")), ("ebsAzConfiguration", "single-az")]).await.prices()
    }
}

async fn listing(account: &Account, terms: &[(&str, &str)]) -> Listing {
    let region = async {
        let Some(name) = account.location().zone.as_deref() else { return account.region().map(str::to_owned) };
        let group = named(&zones(account).await?, name).and_then(AvailabilityZone::network_border_group).map(str::to_owned);
        group.ok_or_else(|| {
            PROVIDER.refuse(
                name,
                Refusal::Unsupported(
                    "its prices follow from its network border group, and the region has no zone of this name. Name one that `aws ec2 describe-availability-zones --all-availability-zones` lists",
                ),
            )
        })
    };
    match region.await {
        Ok(region) => on_demand(account.config(), "AmazonEC2", terms.iter().copied().chain([("regionCode", region.as_str())])).await,
        Err(unplaced) => Listing { failure: Some(unplaced), ..Listing::default() },
    }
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

fn named<'zones>(zones: &'zones [AvailabilityZone], name: &str) -> Option<&'zones AvailabilityZone> { zones.iter().find(|zone| [zone.zone_id(), zone.zone_name()].contains(&Some(name))) }

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}
