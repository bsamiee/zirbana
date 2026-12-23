use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_cloudwatch::operation::get_metric_data::GetMetricDataOutput;
use aws_sdk_cloudwatch::primitives::DateTime;
use aws_sdk_cloudwatch::types::{Dimension, Metric, MetricDataQuery, MetricStat, ScanBy, StatusCode};
use aws_sdk_ec2::Client;
use aws_sdk_ec2::operation::describe_availability_zones::DescribeAvailabilityZonesOutput;
use aws_sdk_ec2::types::{
    ArchitectureType, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy,
    CapacityReservationType, Filter, GpuInfo, InstanceLifecycleType, InstanceMatchCriteria, InstanceStateName, InstanceStorageInfo, InstanceType, InstanceTypeInfo, LocationType, MemoryInfo,
    Placement, ProcessorInfo, Tenancy, UsageClassType, VCpuInfo,
};
use aws_sdk_pricing::types::FilterType;
use aws_types::SdkConfig;
use bytesize::{GB, MIB};
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use zirbana::provider::aws::Ec2;
use zirbana::wire::read;

use crate::account::Provider;
use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, Quota, QuotaScope, ReservedStock, Storage};
use crate::errors::{VendorsError, aws_error, sdk};

// --- [MODELS] --------------------------------------------------------------------------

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

async fn prices(instance: &Ec2, config: &SdkConfig) -> Result<Vec<Price>, VendorsError> {
    let terms = [
        ("regionCode", instance.region.as_str()),
        ("locationType", "AWS Region"),
        ("instanceType", &instance.instance_type),
        ("tenancy", "Shared"),
        ("capacitystatus", "Used"),
        ("operatingSystem", "Linux"),
        ("preInstalledSw", "NA"),
        ("licenseModel", "No License required"),
    ];
    let products = products::<Product>(config, "AmazonEC2", terms).await?;
    let dimensions = products.into_iter().flat_map(|product| product.terms.on_demand.into_values()).flat_map(|term| term.dimensions);
    Ok(dimensions
        .filter(|(_, rate)| rate.unit == "Hrs" && rate.begin_range == "0" && rate.end_range == "Inf")
        .flat_map(|(code, rate)| {
            rate.price_per_unit.into_iter().map(move |(currency, amount)| Price::public(format!("{} ({code}, {})", rate.description, instance.region), currency, amount, Charge::Usage, Period::Hour))
        })
        .collect())
}

pub(crate) async fn products<'filter, T: DeserializeOwned>(config: &SdkConfig, service_code: &str, terms: impl IntoIterator<Item = (&'filter str, &'filter str)>) -> Result<Vec<T>, VendorsError> {
    let config = aws_sdk_pricing::config::Builder::from(config).region(aws_sdk_pricing::config::Region::new("us-east-1")).build();
    let filters = terms
        .into_iter()
        .map(|(field, value)| aws_sdk_pricing::types::Filter::builder().field(field).value(value).r#type(FilterType::TermMatch).build())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(Provider::Aws, "build a pricing catalog query"))?;
    aws_sdk_pricing::Client::from_conf(config)
        .get_products()
        .service_code(service_code)
        .set_filters(Some(filters))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(aws_error("read the pricing catalog"))?
        .iter()
        .map(|json| read(json.as_bytes()).map_err(sdk(Provider::Aws, "decode a pricing catalog product")))
        .collect()
}

fn quota_code(sku: &str) -> Option<&'static str> {
    let family = sku.split_once('.').map_or(sku, |(family, _)| family);
    let prefix = family.split(|character: char| character == '-' || character.is_ascii_digit()).next().unwrap_or(family);
    Some(match prefix {
        "dl" => "L-6E869C2A",
        "f" => "L-74FC7D96",
        "g" | "gr" | "vt" => "L-DB2E81BA",
        "hpc" => "L-F7808C92",
        "u" => "L-43DA4232",
        "inf" => "L-1945791B",
        "p" => "L-417A185B",
        "trn" => "L-2C3B7624",
        "x" => "L-7295265B",
        "a" | "c" | "d" | "h" | "i" | "im" | "is" | "m" | "r" | "t" | "z" => "L-1216C47A",
        _ => return None,
    })
}

async fn quota(client: &Client, config: &SdkConfig, kind: &InstanceType, vcpus: Option<u32>, at: Timestamp) -> Result<Quota, VendorsError> {
    let provider = Provider::Aws;
    let code = quota_code(kind.as_str()).ok_or_else(|| sdk(provider, "identify the EC2 On-Demand quota")(format!("no vCPU quota mapping for {}", kind.as_str())))?;
    let quotas = aws_sdk_servicequotas::Client::new(config);
    let response = quotas.get_service_quota().service_code("ec2").quota_code(code).send().await.map_err(aws_error("read the applied EC2 On-Demand quota"))?;
    let missing = |field| sdk(provider, "read the applied EC2 On-Demand quota")(format!("{code} did not report {field}"));
    let quota = response.quota().ok_or_else(|| missing("a quota"))?;
    let scope = quota
        .quota_arn()
        .and_then(|arn| {
            let ("arn", _, "servicequotas", region, account, _) = arn.splitn(6, ':').collect_tuple()? else { return None };
            (!account.is_empty() && !region.is_empty()).then(|| QuotaScope { account: account.to_owned(), region: Some(region.to_owned()) })
        })
        .ok_or_else(|| missing("its account and Region ARN"))?;
    let limit = quota.value().and_then(|limit| limit.to_u64()).ok_or_else(|| missing("an applied limit"))?;
    let required = vcpus.map(u64::from).ok_or_else(|| missing("the instance type's vCPU count"))?;
    let name = quota.quota_name().unwrap_or(code);
    let sample = async {
        let metric = quota.usage_metric().ok_or_else(|| missing("a usage metric"))?;
        let namespace = metric.metric_namespace().ok_or_else(|| missing("the metric namespace"))?;
        let metric_name = metric.metric_name().ok_or_else(|| missing("the metric name"))?;
        let dimensions =
            metric.metric_dimensions().ok_or_else(|| missing("the metric dimensions"))?.iter().map(|(dimension, value)| Dimension::builder().name(dimension).value(value).build()).collect();
        let stat = metric.metric_statistic_recommendation().filter(|stat| matches!(*stat, "Maximum" | "Sum")).ok_or_else(|| missing("a supported usage statistic"))?;
        let measurement = Metric::builder().namespace(namespace).metric_name(metric_name).set_dimensions(Some(dimensions)).build();
        let query_metric = MetricStat::builder().metric(measurement).period(60).stat(stat).build();
        let query = MetricDataQuery::builder().id("usage").metric_stat(query_metric).return_data(true).build();
        let end = at.as_second();
        let window_start = end.saturating_sub(60 * 10);
        let usage = aws_sdk_cloudwatch::Client::new(config)
            .get_metric_data()
            .metric_data_queries(query)
            .scan_by(ScanBy::TimestampDescending)
            .start_time(DateTime::from_secs(window_start))
            .end_time(DateTime::from_secs(end))
            .into_paginator()
            .send()
            .try_collect()
            .await
            .map_err(aws_error("read EC2 On-Demand vCPU usage"))?;
        let results = usage.iter().flat_map(GetMetricDataOutput::metric_data_results).filter(|row| row.id() == Some("usage")).collect::<Vec<_>>();
        let best = results
            .iter()
            .filter(|row| row.status_code().is_some_and(|status| matches!(status, StatusCode::Complete | StatusCode::PartialData)))
            .flat_map(|row| row.timestamps().iter().zip(row.values()))
            .filter_map(|(timestamp, count)| Some((timestamp, count.ceil().to_u64()?)))
            .max_by_key(|(timestamp, _)| *timestamp)
            .map(|(_, used)| used);
        match best {
            Some(used) => Ok(Some(used)),
            None => results
                .into_iter()
                .find_map(|row| match row.status_code() {
                    Some(status @ (StatusCode::Forbidden | StatusCode::InternalError)) => {
                        let messages = row
                            .messages()
                            .iter()
                            .filter_map(|message| match (message.code(), message.value()) {
                                (Some(message_code), Some(value)) => Some(format!("{message_code}: {value}")),
                                (Some(text), None) | (None, Some(text)) => Some(text.to_owned()),
                                (None, None) => None,
                            })
                            .join("; ");
                        let detail = if messages.is_empty() { format!("CloudWatch returned {}", status.as_str()) } else { format!("CloudWatch returned {} ({messages})", status.as_str()) };
                        let http_status = matches!(status, StatusCode::Forbidden).then_some(reqwest::StatusCode::FORBIDDEN);
                        Some(VendorsError::Sdk { provider, operation: "read EC2 On-Demand vCPU usage", status: http_status, code: Some(status.as_str().to_owned()), source: detail.into() })
                    }
                    _ => None,
                })
                .map_or(Ok(None), Err),
        }
    };
    let used = match sample.await {
        Ok(Some(used)) => used,
        other => inventory_usage(client, code, &scope.account).await.map_err(|error| {
            let metric = other.err().map_or_else(|| "no recent usage datapoint".to_owned(), |failure: VendorsError| failure.to_string());
            let error_code = match &error {
                VendorsError::Sdk { code: inner_code, .. } => inner_code.clone(),
                _ => None,
            };
            VendorsError::Sdk {
                provider,
                operation: "read EC2 On-Demand vCPU usage",
                status: error.status(),
                code: error_code,
                source: format!("{name} has an applied limit of {limit}, {metric}: {error}").into(),
            }
        })?,
    };
    Ok(Quota { scope, name: name.to_owned(), used, limit, required })
}

async fn inventory_usage(client: &Client, quota: &str, account: &str) -> Result<u64, VendorsError> {
    let missing = sdk(Provider::Aws, "calculate EC2 quota usage from inventory");
    let states = Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build();
    let reservations = Filter::builder()
        .name("state")
        .set_values(Some(
            [CapacityReservationState::Assessing, CapacityReservationState::Scheduled, CapacityReservationState::Pending, CapacityReservationState::Active, CapacityReservationState::Delayed]
                .into_iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        ))
        .build();
    let instances = async { client.describe_instances().filters(states).into_paginator().items().send().try_collect().await.map_err(aws_error("list running EC2 instances")) };
    let reservations = async { client.describe_capacity_reservations().filters(reservations).into_paginator().items().send().try_collect().await.map_err(aws_error("list EC2 capacity reservations")) };
    let (instances, reservations) = future::join(instances, reservations).await;
    let class = |name: &str| match quota_code(name) {
        Some(class) => Ok(class == quota),
        None if name.starts_with("mac") => Ok(false),
        None => Err(missing(format!("{name} has no known On-Demand quota class"))),
    };
    let mut counts = BTreeMap::<String, u64>::new();
    for instance in instances?.iter().flat_map(aws_sdk_ec2::types::Reservation::instances) {
        if matches!(instance.instance_lifecycle(), Some(InstanceLifecycleType::Spot | InstanceLifecycleType::CapacityBlock))
            || instance.placement().and_then(Placement::tenancy) == Some(&Tenancy::Host)
        {
            continue;
        }
        let name = instance.instance_type().map(InstanceType::as_str).ok_or_else(|| missing("an active instance omitted its type".to_owned()))?;
        if class(name)? {
            *counts.entry(name.to_owned()).or_default() += 1;
        }
    }
    for reservation in reservations?.iter().filter(|reservation| reservation.reservation_type() != Some(&CapacityReservationType::CapacityBlock) && reservation.owner_id() == Some(account)) {
        let name = reservation.instance_type().ok_or_else(|| missing("a capacity reservation omitted its instance type".to_owned()))?;
        if class(name)? {
            let slots = match reservation.state() {
                Some(CapacityReservationState::Active) => reservation.available_instance_count(),
                _ => reservation.total_instance_count(),
            }
            .and_then(|count| u64::try_from(count).ok())
            .ok_or_else(|| missing(format!("reservation for {name} omitted its instance count")))?;
            *counts.entry(name.to_owned()).or_default() += slots;
        }
    }
    if counts.is_empty() {
        return Ok(0);
    }
    let names = counts.keys().map(|name| InstanceType::from(name.as_str())).collect::<Vec<_>>();
    let offerings = future::join_all(names.chunks(100).map(async |batch| {
        client
            .describe_instance_types()
            .set_instance_types(Some(batch.to_vec()))
            .include_unsupported_in_region(true)
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(aws_error("read instance types for quota usage"))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let cores = offerings.iter().flatten().filter_map(|sku| Some((sku.instance_type()?.as_str(), u64::try_from(sku.v_cpu_info()?.default_v_cpus()?).ok()?))).collect::<BTreeMap<_, _>>();
    counts.into_iter().try_fold(0_u64, |total, (name, count)| {
        let used = cores.get(name.as_str()).and_then(|cores| cores.checked_mul(count)).and_then(|used| used.checked_add(total));
        used.ok_or_else(|| missing(format!("{name} omitted its vCPU count or exceeds the representable quota")))
    })
}

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unconfirmed,
    }
}

async fn reserved(client: &Client, machine: &Ec2, observed: Timestamp) -> Result<Vec<ReservedStock>, VendorsError> {
    let rows = client
        .describe_capacity_reservations()
        .filters(Filter::builder().name("state").values(CapacityReservationState::Active.as_str()).build())
        .filters(Filter::builder().name("instance-type").values(&machine.instance_type).build())
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(aws_error("observe available EC2 capacity reservation slots"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let zone = row.availability_zone_id().or_else(|| row.availability_zone())?;
            let applicable = row.state() == Some(&CapacityReservationState::Active)
                && matches!(row.reservation_type(), None | Some(CapacityReservationType::Default))
                && row.interruptible() != Some(true)
                && row.instance_platform() == Some(&CapacityReservationInstancePlatform::LinuxUnix)
                && row.tenancy() == Some(&CapacityReservationTenancy::Default)
                && row.instance_match_criteria() == Some(&InstanceMatchCriteria::Open)
                && row.placement_group_arn().is_none()
                && row.outpost_arn().is_none()
                && machine.zone.as_deref().is_none_or(|wanted| row.availability_zone() == Some(wanted) || row.availability_zone_id() == Some(wanted))
                && row.instance_type() == Some(machine.instance_type.as_str());
            applicable
                .then(|| {
                    Some(ReservedStock {
                        reservation: row.capacity_reservation_id()?.to_owned(),
                        account: row.owner_id()?.to_owned(),
                        zone: zone.to_owned(),
                        available: row.available_instance_count()?.try_into().ok()?,
                        observed,
                    })
                })
                .flatten()
        })
        .collect())
}

pub(crate) fn architecture(name: &str) -> Arch {
    match name {
        "arm64" | "arm64_mac" => Arch::ARM64,
        "x86_64" | "x86_64_mac" => Arch::Amd64,
        "i386" => Arch::i386,
        _ => Arch::from(name),
    }
}

pub(crate) async fn specification(client: &Client, kind: &InstanceType, region: &str) -> Result<InstanceTypeInfo, VendorsError> {
    let provider = Provider::Aws;
    let specs = client.describe_instance_types().instance_types(kind.clone()).include_unsupported_in_region(true).send().await.map_err(aws_error("describe the EC2 instance type"))?;
    specs.instance_types.into_iter().flatten().find(|spec| spec.instance_type() == Some(kind)).ok_or_else(|| VendorsError::MissingOffering {
        provider,
        sku: kind.as_str().to_owned(),
        location: region.to_owned(),
    })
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

pub(super) async fn observe(instance: &Ec2, config: SdkConfig, at: Timestamp) -> Result<Offering, VendorsError> {
    let provider = Provider::Aws;
    let client = Client::new(&config);
    let kind = InstanceType::from(instance.instance_type.as_str());
    let specs = specification(&client, &kind, &instance.region);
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
    let offered = offered.map_err(aws_error("list Availability Zone offerings"));
    let incomplete = offered.as_ref().is_ok_and(|rows: &Vec<aws_sdk_ec2::types::InstanceTypeOffering>| rows.iter().any(|offer| offer.location.is_none()));
    let offered = offered.map(|rows| rows.into_iter().filter_map(|offer| offer.location).collect::<BTreeSet<_>>());
    let zones = zones.map_err(aws_error("read enabled Availability Zones"));
    let by_id = zones.as_ref().ok().into_iter().flat_map(DescribeAvailabilityZonesOutput::availability_zones).filter_map(|zone| zone.zone_id().map(|id| (id, zone))).collect::<BTreeMap<_, _>>();
    let selected = instance.zone.as_deref();
    let found = selected.and_then(|name| by_id.values().copied().find(|zone| zone.zone_id() == Some(name) || zone.zone_name() == Some(name)));
    let location = Location::Zone { region: Some(instance.region.clone()) };
    let unsupported = spec.supported_in_region() == Some(false);
    let mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    let on_demand = !unsupported && !mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand);
    let place = |id: &str| {
        let availability = match (by_id.get(id), offered.as_ref().ok(), on_demand) {
            _ if unsupported => Availability::Unavailable,
            (_, _, false) if mac || !spec.supported_usage_classes().is_empty() => Availability::Unavailable,
            (_, Some(offered), _) if !offered.contains(id) && !incomplete => Availability::Unavailable,
            (Some(zone), _, _) if availability(zone) == Availability::Unavailable => Availability::Unavailable,
            (Some(zone), Some(offered), true) if offered.contains(id) => availability(zone),
            _ => Availability::Unconfirmed,
        };
        Place { location: location.clone(), id: id.to_owned(), availability }
    };
    let places = match (selected, found, offered.as_ref().ok()) {
        (Some(name), None, _) =>
            BTreeSet::from([Place { location: location.clone(), id: name.to_owned(), availability: if unsupported || zones.is_ok() { Availability::Unavailable } else { Availability::Unconfirmed } }]),
        (Some(name), Some(zone), _) => BTreeSet::from([place(zone.zone_id().unwrap_or(name))]),
        (None, _, _) if unsupported => BTreeSet::from([Place { location: Location::Region, id: instance.region.clone(), availability: Availability::Unavailable }]),
        (None, _, Some(ids)) if ids.is_empty() && !incomplete => BTreeSet::from([Place { location: Location::Region, id: instance.region.clone(), availability: Availability::Unavailable }]),
        (None, _, Some(ids)) if incomplete => by_id.keys().copied().chain(ids.iter().map(String::as_str)).map(place).collect(),
        (None, _, Some(ids)) => ids.iter().map(|id| place(id)).collect(),
        (None, _, None) => by_id.keys().map(|id| place(id)).collect(),
    };
    let zone_type = found.and_then(AvailabilityZone::zone_type);
    let price_applicable = on_demand && (selected.is_none() || zone_type == Some("availability-zone"));
    let price = async { if price_applicable { prices(instance, &config).await } else { Ok(Vec::new()) } };
    let hardware = hardware(&spec);
    let applied = async { if on_demand { quota(&client, &config, &kind, hardware.vcpus, at).await.map(Some) } else { Ok(None) } };
    let stock = async { if on_demand { reserved(&client, instance, at).await } else { Ok(Vec::new()) } };
    let (quota, prices, stock) = future::join3(applied, price, stock).await;
    let unresolved = [offered.as_ref().err(), zones.as_ref().err(), quota.as_ref().err(), stock.as_ref().err()]
        .into_iter()
        .flatten()
        .map(ToString::to_string)
        .chain(incomplete.then(|| "EC2 returned a SKU offering without an Availability Zone ID".to_owned()))
        .collect();
    let pricing_unresolved = match &prices {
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
    Ok(Offering {
        hardware,
        catalog_free_tier_eligible: spec.free_tier_eligible(),
        quotas: quota.into_iter().flatten().collect(),
        reserved_stock: stock.unwrap_or_default(),
        unresolved,
        storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
        places,
        prices: prices.unwrap_or_default(),
        pricing_unresolved,
        ..Offering::new(provider, instance.instance_type.clone())
    })
}
