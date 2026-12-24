use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::operation::describe_availability_zones::DescribeAvailabilityZonesOutput;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, Filter, GpuInfo, InstanceStorageInfo, InstanceType, InstanceTypeInfo, InstanceTypeOffering, LocationType,
    MemoryInfo, ProcessorInfo, UsageClassType, VCpuInfo,
};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use bytesize::{GB, MIB};
use futures::future::{join_all, join3};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::Price;
use zirbana_costs::prices::aws::{Product, on_demand};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;
use crate::quotas::Quota;
use crate::reservations::Reservation;
use crate::{quotas, reservations};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    fn offers(&self, _: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> {
        let priced = async move {
            let products = machine_prices(self, None).await;
            let failure = products.as_ref().err().map(ToString::to_string);
            let mut prices = products.unwrap_or_default().into_iter().filter_map(|mut product| Some((product.attributes.remove("instanceType")?, product.prices))).collect::<BTreeMap<_, _>>();
            let types = Client::new(self.config()).describe_instance_types().into_paginator().items().send().into_stream_03x();
            types.map_err(read_error("list the EC2 instance types")).map_ok(move |spec| {
                let name = spec.instance_type().map_or_default(|kind| kind.as_str().to_owned());
                let availability = if sells_on_demand(&spec) { Availability::Offered } else { Availability::Unavailable };
                let locations = [Location { kind: LocationKind::Region, id: region(self).to_owned(), availability }].into();
                Offer { locations, prices: prices.remove(&name).unwrap_or_default(), price_warnings: failure.clone().into_iter().collect(), ..described(name, &spec) }
            })
        };
        stream::once(priced).flatten().boxed()
    }

    async fn offer(&self, size: &Size, _: Timestamp) -> Result<Offer, ProviderError> {
        let (client, size) = (Client::new(self.config()), size.name(PROVIDER)?);
        let offered = client
            .describe_instance_type_offerings()
            .location_type(LocationType::AvailabilityZoneId)
            .filters(Filter::builder().name("instance-type").values(size).build())
            .into_paginator()
            .items()
            .send()
            .try_collect();
        let (spec, offered, zones) = join3(instance_type(&client, size), offered, client.describe_availability_zones().all_availability_zones(true).send()).await;
        let spec = spec?;
        let offered: Result<Vec<InstanceTypeOffering>, _> = offered.map_err(read_error("list Availability Zone offerings"));
        let zones = zones.map_err(read_error("read enabled Availability Zones"));
        let selected = self.location().zone.as_deref();
        let is_selected = |zone: &&AvailabilityZone| [zone.zone_id(), zone.zone_name()].contains(&selected);
        let zone_type = zones.as_ref().ok().and_then(|zones| zones.availability_zones().iter().find(is_selected)?.zone_type());
        let prices = match (sells_on_demand(&spec), selected, zone_type) {
            (false, ..) => Ok(Vec::new()),
            (true, None, _) | (true, _, Some("availability-zone")) => match machine_prices(self, Some(size)).await {
                Ok(products) if products.iter().all(|product| product.prices.is_empty()) => Err("No public Linux On-Demand rate matched the instance type and location".to_owned()),
                products => products.map(|products| products.into_iter().flat_map(|product| product.prices).collect()).map_err(|error| error.to_string()),
            },
            (true, _, Some(kind)) => Err(format!("Public Region pricing does not cover {kind} locations")),
            (true, _, None) => Err("The selected zone's type could not be determined for pricing".to_owned()),
        };
        let (prices, price_warnings) = prices.map_or_else(|warning| (Vec::new(), vec![warning]), |prices: Vec<Price>| (prices, Vec::new()));
        let warnings = [offered.as_ref().err(), zones.as_ref().err()].into_iter().flatten().map(ToString::to_string).collect();
        Ok(Offer { locations: locations(self, &spec, offered.as_deref().ok(), zones.as_ref().ok()), prices, warnings, price_warnings, ..described(size.to_owned(), &spec) })
    }

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> {
        let (client, size) = (Client::new(self.config()), size.name(PROVIDER)?);
        let spec = instance_type(&client, size).await?;
        if !sells_on_demand(&spec) {
            return Ok((Vec::new(), Vec::new()));
        }
        Ok(match quotas::aws::read(self, size, hardware(&spec).vcpus, at).await {
            Ok(quota) => (vec![quota], Vec::new()),
            Err(error) => (Vec::new(), vec![error.to_string()]),
        })
    }

    async fn reservations(&self, size: &Size, at: Timestamp) -> Result<Vec<Reservation>, ProviderError> { reservations::aws::read(self, size.name(PROVIDER)?, at).await }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let terms = [("regionCode", region(self)), ("productFamily", "Storage"), ("volumeApiName", kind.unwrap_or("gp3"))];
        on_demand(self.config(), "AmazonEC2", terms).await.map(|products| products.into_iter().flat_map(|product| product.prices).collect())
    }
}

fn region(account: &Account) -> &str { account.location().region.as_deref().unwrap_or_default() }

async fn machine_prices(account: &Account, size: Option<&str>) -> Result<Vec<Product>, ProviderError> {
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

async fn instance_type(client: &Client, size: &str) -> Result<InstanceTypeInfo, ProviderError> {
    let unlisted = || PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type"));
    instance_types(client, vec![size.into()]).await?.remove(size).ok_or_else(unlisted)
}

fn sells_on_demand(spec: &InstanceTypeInfo) -> bool {
    let is_mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    spec.supported_in_region() != Some(false) && !is_mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand)
}

fn described(name: String, spec: &InstanceTypeInfo) -> Offer {
    let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
    Offer {
        hardware: hardware(spec),
        free_tier_eligible: spec.free_tier_eligible(),
        storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
        ..Offer::new(PROVIDER, name)
    }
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

// --- [LOCATIONS]

fn locations(account: &Account, spec: &InstanceTypeInfo, offered: Option<&[InstanceTypeOffering]>, zones: Option<&DescribeAvailabilityZonesOutput>) -> BTreeSet<Location> {
    let listed = zones.into_iter().flat_map(DescribeAvailabilityZonesOutput::availability_zones).collect::<Vec<_>>();
    let is_complete = offered.is_some_and(|rows| rows.iter().all(|row| row.location().is_some()));
    let offered = offered.map(|rows| rows.iter().filter_map(InstanceTypeOffering::location).collect::<BTreeSet<_>>());
    let at = |id: &str, availability| Location { kind: LocationKind::Zone { region: Some(region(account).to_owned()) }, id: id.to_owned(), availability };
    let whole = |availability| BTreeSet::from([Location { kind: LocationKind::Region, id: region(account).to_owned(), availability }]);
    let locate = |id: &str| {
        let zone = listed.iter().find(|zone| zone.zone_id() == Some(id)).map(|zone| availability(zone));
        let availability = match (zone, offered.as_ref().map(|offered| offered.contains(id))) {
            _ if !sells_on_demand(spec) => Availability::Unavailable,
            (Some(Availability::Unavailable), _) => Availability::Unavailable,
            (_, Some(false)) if is_complete => Availability::Unavailable,
            (Some(zone), Some(true)) => zone,
            _ => Availability::Unknown,
        };
        at(id, availability)
    };
    match (account.location().zone.as_deref(), &offered) {
        (Some(name), _) => match listed.iter().find(|zone| [zone.zone_id(), zone.zone_name()].contains(&Some(name))) {
            Some(zone) => [locate(zone.zone_id().unwrap_or(name))].into(),
            None => [at(name, if zones.is_some() { Availability::Unavailable } else { Availability::Unknown })].into(),
        },
        (None, _) if !sells_on_demand(spec) => whole(Availability::Unavailable),
        (None, Some(offered)) if offered.is_empty() && is_complete => whole(Availability::Unavailable),
        (None, Some(offered)) if is_complete => offered.iter().map(|id| locate(id)).collect(),
        (None, offered) => listed.iter().filter_map(|zone| zone.zone_id()).chain(offered.iter().flatten().copied()).map(locate).collect(),
    }
}

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}
