use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, Filter, GpuInfo, InstanceStorageInfo, InstanceType, InstanceTypeInfo, LocationType, MemoryInfo,
    ProcessorInfo, UsageClassType, VCpuInfo,
};
use bytesize::GB;
use futures::future::{join_all, join3};
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::aws::on_demand;
use zirbana_costs::prices::{Listing, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;
use crate::quotas;
use crate::quotas::{Quota, Reservation};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, size) = (Client::new(self.config()), size.map(|size| size.name(PROVIDER)).transpose()?);
        let types = async {
            match size {
                Some(size) => instance_types(&client, vec![size.into()]).await.map(|types| types.into_values().collect()),
                None => client.describe_instance_types().into_paginator().items().send().try_collect().await.map_err(read_error("list the EC2 instance types")),
            }
        };
        let filter = size.map(|size| vec![Filter::builder().name("instance-type").values(size).build()]);
        let offered = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filter).into_paginator().items().send().try_collect();
        let zones = client.describe_availability_zones().all_availability_zones(true).send();
        let (types, offered, zones) = join3(types, offered, zones).await;
        let types: Vec<InstanceTypeInfo> = types?;
        let offered = offered.map_err(read_error("list Availability Zone offerings"));
        let zones = zones.map(|answer| answer.availability_zones.unwrap_or_default()).map_err(read_error("read enabled Availability Zones"));
        let selected = self.location().zone.as_deref();
        let selected_type = zones.as_ref().ok().and_then(|zones| zones.iter().find(|zone| is_named(zone, selected))?.zone_type());
        let listing = match (selected, selected_type) {
            (None, _) | (_, Some("availability-zone")) => machine_prices(self, size).await,
            (Some(zone), _) => PROVIDER.refuse(zone, Refusal::Unsupported("the public prices cover Availability Zones alone")).into(),
        };
        let warnings = [offered.as_ref().err(), zones.as_ref().err()].into_iter().flatten().map(ToString::to_string).collect::<Vec<_>>();
        let offers = types.iter().filter_map(|spec| {
            let kind = spec.instance_type()?;
            let offered = offered.as_ref().ok().map(|rows| rows.iter().filter(|row| row.instance_type() == Some(kind)).filter_map(|row| row.location()).collect());
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            let (prices, price_warnings) = listing.quote(kind.as_str(), |product| product.has("instanceType", kind.as_str()));
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations(self, spec, offered.as_ref(), zones.as_deref().ok()),
                prices,
                warnings: warnings.clone(),
                price_warnings,
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let size = size.name(PROVIDER)?;
        let types = instance_types(&Client::new(self.config()), vec![size.into()]).await?;
        let spec = types.get(size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
        Ok(if sells_on_demand(spec) { vec![quotas::aws::read(self, size, hardware(spec).vcpus, at).await] } else { Vec::new() })
    }

    async fn reservations(&self, size: &Size, at: Timestamp) -> Result<Vec<Reservation>, ProviderError> { quotas::aws::reservations(self, size.name(PROVIDER)?, at).await }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        on_demand(self.config(), "AmazonEC2", [("regionCode", region(self)), ("productFamily", "Storage"), ("volumeApiName", kind.unwrap_or("gp3"))]).await.prices()
    }
}

fn region(account: &Account) -> &str { account.location().region.as_deref().unwrap_or_default() }

async fn machine_prices(account: &Account, size: Option<&str>) -> Listing {
    let terms = [
        ("regionCode", region(account)),
        ("locationType", "AWS Region"),
        ("tenancy", "Shared"),
        ("capacitystatus", "Used"),
        ("operatingSystem", "Linux"),
        ("preInstalledSw", "NA"),
        ("licenseModel", "No License required"),
    ];
    on_demand(account.config(), "AmazonEC2", terms.into_iter().chain(size.map(|size| ("instanceType", size)))).await
}

// --- [SPECIFICATIONS]

pub(crate) async fn instance_types(client: &Client, names: Vec<InstanceType>) -> Result<BTreeMap<String, InstanceTypeInfo>, ProviderError> {
    let batches = names.chunks(100).map(async |batch| client.describe_instance_types().set_instance_types(Some(batch.to_vec())).include_unsupported_in_region(true).send().await);
    let answers = join_all(batches).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(read_error("describe the EC2 instance types"))?;
    Ok(answers.into_iter().flat_map(|answer| answer.instance_types.unwrap_or_default()).filter_map(|spec| Some((spec.instance_type()?.as_str().to_owned(), spec))).collect())
}

fn sells_on_demand(spec: &InstanceTypeInfo) -> bool {
    let is_mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    spec.supported_in_region() != Some(false) && !is_mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand)
}

pub(crate) fn hardware(spec: &InstanceTypeInfo) -> Hardware {
    Hardware {
        gpus: spec.gpu_info().into_iter().flat_map(GpuInfo::gpus).try_fold(0_u32, |total, gpu| total.checked_add(gpu.count()?.try_into().ok()?)),
        architectures: spec.processor_info().into_iter().flat_map(ProcessorInfo::supported_architectures).map(|arch| architecture(arch.as_str())).collect(),
        ..Hardware::sized(spec.v_cpu_info().and_then(VCpuInfo::default_v_cpus), spec.memory_info().and_then(MemoryInfo::size_in_mib))
    }
}

// --- [LOCATIONS]

fn is_named(zone: &AvailabilityZone, name: Option<&str>) -> bool { [zone.zone_id(), zone.zone_name()].contains(&name) }

fn locations(account: &Account, spec: &InstanceTypeInfo, offered: Option<&BTreeSet<&str>>, zones: Option<&[AvailabilityZone]>) -> BTreeSet<Location> {
    let (selected, sells) = (account.location().zone.as_deref(), sells_on_demand(spec));
    if selected.is_none() && (!sells || offered.is_some_and(BTreeSet::is_empty)) {
        return [Location { kind: LocationKind::Region, id: region(account).to_owned(), availability: Availability::Unavailable }].into();
    }
    let listed = zones.unwrap_or_default();
    let locate = |id: &str| {
        let zone = listed.iter().find(|zone| is_named(zone, Some(id)));
        let id = zone.and_then(AvailabilityZone::zone_id).unwrap_or(id);
        let availability = match (zone.map(availability), offered.map(|ids| ids.contains(id))) {
            _ if !sells => Availability::Unavailable,
            (None, _) if zones.is_some() => Availability::Unavailable,
            (Some(Availability::Unavailable), _) | (Some(_), Some(false)) => Availability::Unavailable,
            (Some(state), Some(true)) => state,
            _ => Availability::Unknown,
        };
        Location { kind: LocationKind::Zone { region: Some(region(account).to_owned()) }, id: id.to_owned(), availability }
    };
    match (selected, offered) {
        (Some(name), _) => [locate(name)].into(),
        (None, Some(ids)) => ids.iter().map(|id| locate(id)).collect(),
        (None, None) => listed.iter().filter_map(AvailabilityZone::zone_id).map(locate).collect(),
    }
}

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}
