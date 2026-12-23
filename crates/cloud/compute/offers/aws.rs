use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_ec2::Client;
use aws_sdk_ec2::operation::describe_availability_zones::DescribeAvailabilityZonesOutput;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, Filter, GpuInfo, InstanceStorageInfo, InstanceType, InstanceTypeInfo, LocationType, MemoryInfo,
    ProcessorInfo, UsageClassType, VCpuInfo,
};
use bytesize::{GB, MIB};
use futures::future;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::aws::{products, read_error};
use zirbana_accounts::{Provider, ProviderError};

use super::{Availability, Charge, Location, LocationKind, Offer, Period, Price, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::aws::Machines;
use crate::{quotas, reservations};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Product {
    terms: Terms,
}

#[derive(Deserialize)]
struct Terms {
    #[serde(rename = "OnDemand", default)]
    on_demand: BTreeMap<String, Term>,
}

#[derive(Deserialize)]
struct Term {
    #[serde(rename = "priceDimensions")]
    dimensions: BTreeMap<String, Rate>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rate {
    description: String,
    unit: String,
    begin_range: String,
    end_range: String,
    price_per_unit: BTreeMap<String, Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(machines: &Machines, at: Timestamp) -> Result<Offer, ProviderError> {
    let provider = Provider::Aws;
    let client = &machines.region.client;
    let kind = InstanceType::from(machines.instance_type.as_str());
    let specs = instance_type(client, &kind, &machines.region.name);
    let offered = client
        .describe_instance_type_offerings()
        .location_type(LocationType::AvailabilityZoneId)
        .filters(Filter::builder().name("instance-type").values(kind.as_str()).build())
        .into_paginator()
        .items()
        .send()
        .try_collect();
    let zones = client.describe_availability_zones().all_availability_zones(true).send();
    let (specs, offered, zones) = future::join3(specs, offered, zones).await;
    let spec = specs?;
    let offered = offered.map_err(read_error("list Availability Zone offerings"));
    let incomplete = offered.as_ref().is_ok_and(|rows: &Vec<aws_sdk_ec2::types::InstanceTypeOffering>| rows.iter().any(|offer| offer.location.is_none()));
    let offered = offered.map(|rows| rows.into_iter().filter_map(|offer| offer.location).collect::<BTreeSet<_>>());
    let zones = zones.map_err(read_error("read enabled Availability Zones"));
    let by_id = zones.as_ref().ok().into_iter().flat_map(DescribeAvailabilityZonesOutput::availability_zones).filter_map(|zone| zone.zone_id().map(|id| (id, zone))).collect::<BTreeMap<_, _>>();
    let selected = machines.region.zone.as_deref();
    let found = selected.and_then(|name| by_id.values().copied().find(|zone| zone.zone_id() == Some(name) || zone.zone_name() == Some(name)));
    let kind_of_zone = LocationKind::Zone { region: Some(machines.region.name.clone()) };
    let unsupported = spec.supported_in_region() == Some(false);
    let mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    let on_demand = !unsupported && !mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand);
    let locate = |id: &str| {
        let availability = match (by_id.get(id), offered.as_ref().ok(), on_demand) {
            _ if unsupported => Availability::Unavailable,
            (_, _, false) if mac || !spec.supported_usage_classes().is_empty() => Availability::Unavailable,
            (_, Some(offered), _) if !offered.contains(id) && !incomplete => Availability::Unavailable,
            (Some(zone), _, _) if availability(zone) == Availability::Unavailable => Availability::Unavailable,
            (Some(zone), Some(offered), true) if offered.contains(id) => availability(zone),
            _ => Availability::Unknown,
        };
        Location { kind: kind_of_zone.clone(), id: id.to_owned(), availability }
    };
    let locations = match (selected, found, offered.as_ref().ok()) {
        (Some(name), None, _) =>
            BTreeSet::from([Location { kind: kind_of_zone.clone(), id: name.to_owned(), availability: if unsupported || zones.is_ok() { Availability::Unavailable } else { Availability::Unknown } }]),
        (Some(name), Some(zone), _) => BTreeSet::from([locate(zone.zone_id().unwrap_or(name))]),
        (None, _, _) if unsupported => BTreeSet::from([Location { kind: LocationKind::Region, id: machines.region.name.clone(), availability: Availability::Unavailable }]),
        (None, _, Some(ids)) if ids.is_empty() && !incomplete => BTreeSet::from([Location { kind: LocationKind::Region, id: machines.region.name.clone(), availability: Availability::Unavailable }]),
        (None, _, Some(ids)) if incomplete => by_id.keys().copied().chain(ids.iter().map(String::as_str)).map(locate).collect(),
        (None, _, Some(ids)) => ids.iter().map(|id| locate(id)).collect(),
        (None, _, None) => by_id.keys().map(|id| locate(id)).collect(),
    };
    let zone_type = found.and_then(AvailabilityZone::zone_type);
    let price_applicable = on_demand && (selected.is_none() || zone_type == Some("availability-zone"));
    let price = async { if price_applicable { prices(machines).await } else { Ok(Vec::new()) } };
    let hardware = hardware(&spec);
    let applied = async { if on_demand { quotas::aws::read(machines, hardware.vcpus).await.map(Some) } else { Ok(None) } };
    let reserved = async { if on_demand { reservations::aws::read(machines, at).await } else { Ok(Vec::new()) } };
    let (quota, prices, reservations) = future::join3(applied, price, reserved).await;
    let warnings = [offered.as_ref().err(), zones.as_ref().err(), quota.as_ref().err(), reservations.as_ref().err()]
        .into_iter()
        .flatten()
        .map(ToString::to_string)
        .chain(incomplete.then(|| "EC2 returned a SKU offering without an Availability Zone ID".to_owned()))
        .collect();
    let price_warnings = match &prices {
        Err(error) => vec![error.to_string()],
        Ok(prices) if price_applicable && prices.is_empty() => vec!["No public Linux On-Demand rate matched the instance type and location".to_owned()],
        Ok(_) if on_demand && !price_applicable => match zone_type {
            Some(zone_kind) => vec![format!("Public Region pricing does not cover {zone_kind} locations")],
            None if found.is_none() && zones.is_ok() => Vec::new(),
            None => vec!["Pricing skipped because the selected zone's type could not be determined".to_owned()],
        },
        _ => Vec::new(),
    };
    let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
    Ok(Offer {
        hardware,
        free_tier_eligible: spec.free_tier_eligible(),
        quotas: quota.into_iter().flatten().collect(),
        reservations: reservations.unwrap_or_default(),
        storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
        locations,
        prices: prices.unwrap_or_default(),
        warnings,
        price_warnings,
        ..Offer::new(provider, machines.instance_type.clone())
    })
}

async fn prices(machines: &Machines) -> Result<Vec<Price>, ProviderError> {
    let terms = [
        ("regionCode", machines.region.name.as_str()),
        ("locationType", "AWS Region"),
        ("instanceType", &machines.instance_type),
        ("tenancy", "Shared"),
        ("capacitystatus", "Used"),
        ("operatingSystem", "Linux"),
        ("preInstalledSw", "NA"),
        ("licenseModel", "No License required"),
    ];
    let products = products::<Product>(&machines.config, "AmazonEC2", terms).await?;
    let dimensions = products.into_iter().flat_map(|product| product.terms.on_demand.into_values()).flat_map(|term| term.dimensions);
    Ok(dimensions
        .filter(|(_, rate)| rate.unit == "Hrs" && rate.begin_range == "0" && rate.end_range == "Inf")
        .flat_map(|(code, rate)| {
            rate.price_per_unit
                .into_iter()
                .map(move |(currency, amount)| Price::public(format!("{} ({code}, {})", rate.description, machines.region.name), currency, amount, Charge::Usage, Period::Hour))
        })
        .collect())
}

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}

pub(crate) async fn instance_type(client: &Client, kind: &InstanceType, region: &str) -> Result<InstanceTypeInfo, ProviderError> {
    let provider = Provider::Aws;
    let specs = client.describe_instance_types().instance_types(kind.clone()).include_unsupported_in_region(true).send().await.map_err(read_error("describe the EC2 instance type"))?;
    specs
        .instance_types
        .into_iter()
        .flatten()
        .find(|spec| spec.instance_type() == Some(kind))
        .ok_or_else(|| ProviderError::sdk(provider, "describe the EC2 instance type")(format!("{} is not listed in {region}", kind.as_str())))
}

pub(crate) fn hardware(spec: &InstanceTypeInfo) -> Hardware {
    Hardware {
        vcpus: spec.v_cpu_info().and_then(VCpuInfo::default_v_cpus).and_then(|cpus| u32::try_from(cpus).ok()).filter(|&cpus| cpus > 0),
        memory_bytes: spec.memory_info().and_then(MemoryInfo::size_in_mib).and_then(|mib| u64::try_from(mib).ok()?.checked_mul(MIB)).filter(|&bytes| bytes > 0),
        gpus: spec.gpu_info().into_iter().flat_map(GpuInfo::gpus).try_fold(0_u32, |total, gpu| total.checked_add(gpu.count()?.try_into().ok()?)),
        architectures: spec.processor_info().into_iter().flat_map(ProcessorInfo::supported_architectures).map(|arch| architecture(arch.as_str())).collect(),
        ..Hardware::default()
    }
}
