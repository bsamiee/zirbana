use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, Filter, GpuInfo, InstanceStorageInfo, InstanceType, InstanceTypeInfo, LocationType, MemoryInfo,
    ProcessorInfo, UsageClassType, VCpuInfo,
};
use bytesize::GB;
use futures::future::{join, join_all, join3};
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::aws::on_demand;
use zirbana_costs::prices::{Listing, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, region, selected) = (Client::new(self.config()), self.region()?, self.location().zone.as_deref());
        let size = size.map(|size| size.name(PROVIDER)).transpose()?;
        let types = async {
            match size {
                Some(size) => instance_type(self, region, size).await.map(|found| found.into_iter().collect()),
                None => client.describe_instance_types().max_results(100).into_paginator().items().send().try_collect().await.map_err(read_error("list the EC2 instance types")),
            }
        };
        let filter = size.map(|size| vec![Filter::builder().name("instance-type").values(size).build()]);
        let offered = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filter).max_results(1000).into_paginator().items().send().try_collect();
        let quoted = async {
            match selected {
                None => join(zones(&client), machine_prices(self, region, size)).await,
                Some(name) => {
                    let zones = zones(&client).await;
                    let listing = match price_region(zones.as_deref().unwrap_or_default(), name) {
                        Ok(group) => machine_prices(self, group, size).await,
                        Err(unpriced) => Listing { products: Vec::new(), failure: Some(unpriced) },
                    };
                    (zones, listing)
                }
            }
        };
        let (types, offered, (zones, listing)) = join3(types, offered, quoted).await;
        let types: Vec<InstanceTypeInfo> = types?;
        let offered = offered.map_err(read_error("list the zones that offer EC2 instance types"));
        let notes = [offered.as_ref().err(), zones.as_ref().err()].into_iter().flatten().map(|error| Report::new(error).to_string()).collect::<Vec<_>>();
        let sold = offered.as_ref().ok().map(|rows| rows.iter().filter_map(|row| Some((row.instance_type()?, row.location()?))).collect::<BTreeSet<_>>());
        let places = zones.as_ref().ok().map(|zones| places(zones, region, selected));
        let offers = types.iter().filter_map(|spec| {
            let kind = spec.instance_type()?;
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            let (prices, price_warnings) = listing.quote(kind.as_str(), |product| product.has("instanceType", kind.as_str()));
            let is_offered = |zone: &str| sold.as_ref().map(|sold| sold.contains(&(kind, zone)));
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations(region, places.as_deref(), sells_on_demand(spec), is_offered),
                prices,
                notes: notes.clone(),
                price_warnings,
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: NonZero<u64>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let region = match self.location().zone.as_deref() {
            Some(name) => price_region(&zones(&Client::new(self.config())).await?, name)?.to_owned(),
            None => self.region()?.to_owned(),
        };
        let terms = [("regionCode", region.as_str()), ("productFamily", "Storage"), ("volumeApiName", kind.unwrap_or("gp3")), ("ebsAzConfiguration", "single-az")];
        on_demand(self.config(), "AmazonEC2", terms).await.prices()
    }
}

async fn machine_prices(account: &Account, region: &str, size: Option<&str>) -> Listing {
    let terms = [
        ("regionCode", region),
        ("marketoption", "OnDemand"),
        ("tenancy", "Shared"),
        ("capacitystatus", "Used"),
        ("operatingSystem", "Linux"),
        ("preInstalledSw", "NA"),
        ("licenseModel", "No License required"),
    ];
    on_demand(account.config(), "AmazonEC2", terms.into_iter().chain(size.map(|size| ("instanceType", size)))).await
}

fn price_region<'zones>(zones: &'zones [AvailabilityZone], name: &str) -> Result<&'zones str, ProviderError> {
    let group = named(zones, name).and_then(AvailabilityZone::network_border_group);
    group.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("its prices follow from its network border group, and none was read for a zone of this name")))
}

// --- [SPECIFICATIONS]

pub(crate) async fn instance_type(account: &Account, region: &str, name: &str) -> Result<Option<InstanceTypeInfo>, ProviderError> {
    account
        .cached(&format!("{region}/{name}"), async || {
            let client = Client::new(&account.at(&zirbana_accounts::Location { region: Some(region.to_owned()), zone: None }));
            Ok(instance_types(&client, vec![name.into()]).await?.into_values().next())
        })
        .await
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

async fn zones(client: &Client) -> Result<Vec<AvailabilityZone>, ProviderError> {
    let answer = client.describe_availability_zones().all_availability_zones(true).send().await.map_err(read_error("read the zones of the region"))?;
    Ok(answer.availability_zones.unwrap_or_default())
}

fn named<'zones>(zones: &'zones [AvailabilityZone], name: &str) -> Option<&'zones AvailabilityZone> { zones.iter().find(|zone| [zone.zone_id(), zone.zone_name()].contains(&Some(name))) }

fn places<'zones>(zones: &'zones [AvailabilityZone], region: &str, selected: Option<&'zones str>) -> Vec<(&'zones str, Availability)> {
    let placed = |zone: &'zones AvailabilityZone| Some((zone.zone_id()?, availability(zone)));
    match selected {
        Some(name) => vec![named(zones, name).and_then(placed).unwrap_or((name, Availability::Unavailable))],
        None => zones.iter().filter(|zone| zone.network_border_group() == Some(region)).filter_map(placed).collect(),
    }
}

fn locations(region: &str, places: Option<&[(&str, Availability)]>, sells: bool, is_offered: impl Fn(&str) -> Option<bool>) -> BTreeSet<Location> {
    let unread = || Location { kind: LocationKind::Region, id: region.to_owned(), availability: if sells { Availability::Unknown } else { Availability::Unavailable } };
    let located = |&(id, state): &(&str, Availability)| {
        let availability = match is_offered(id) {
            Some(true) if sells => state,
            None if sells => state.max(Availability::Unknown),
            _ => Availability::Unavailable,
        };
        Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: id.to_owned(), availability }
    };
    places.map_or_else(|| [unread()].into(), |places| places.iter().map(located).collect())
}

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}
