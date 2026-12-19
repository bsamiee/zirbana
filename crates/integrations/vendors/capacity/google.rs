use std::collections::BTreeMap;

use bytesize::{GIB, MIB};
use futures::{TryStreamExt, future};
use google_cloud_auth::credentials::Credentials;
use google_cloud_compute_v1::client::{MachineTypes, Projects, Regions, Zones};
use google_cloud_compute_v1::model::MachineType;
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::machine_type::Architecture;
use google_cloud_compute_v1::model::quota::Metric;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_monitoring_v3::client::MetricService;
use google_cloud_monitoring_v3::model::TimeInterval;
use google_cloud_monitoring_v3::model::list_time_series_request::TimeSeriesView;
use google_cloud_wkt::Timestamp;
use itertools::Itertools;
use jiff::SignedDuration;
use oci_spec::image::Arch;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use zirbana_document::google::Compute;

use crate::capacity::{Availability, Hardware, Location, Offering, Place, Quota, Storage};
use crate::{Provider, VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

enum Pool {
    Legacy(Metric),
    Family(Family),
}

struct Family {
    metric: &'static str,
    dimension: &'static str,
    name: &'static str,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cpu_pool(series: &str) -> Result<Option<Pool>, VendorsError> {
    let dimension = |name| Pool::Family(Family { metric: "cpus_per_vm_family", dimension: "vm_family", name });
    let pool = match series {
        "n1" | "e2" | "f1" | "g1" | "custom" => Pool::Legacy(Metric::Cpus),
        "n2" => Pool::Legacy(Metric::N2Cpus),
        "n2d" => Pool::Legacy(Metric::N2DCpus),
        "t2a" => Pool::Legacy(Metric::T2ACpus),
        "t2d" => Pool::Legacy(Metric::T2DCpus),
        "c2" => Pool::Legacy(Metric::C2Cpus),
        "c2d" => Pool::Legacy(Metric::C2DCpus),
        "c3" => Pool::Legacy(Metric::C3Cpus),
        "m1" => Pool::Legacy(Metric::M1Cpus),
        "m2" => Pool::Legacy(Metric::M2Cpus),
        "m3" => Pool::Legacy(Metric::M3Cpus),
        "c3d" => dimension("C3D"),
        "c4" => dimension("C4"),
        "c4a" => dimension("C4A"),
        "c4d" => dimension("C4D"),
        "c4n" => dimension("C4N"),
        "h3" => dimension("H3"),
        "h4d" => dimension("H4D"),
        "m4" | "m4n" => dimension("M4"),
        "n4" => dimension("N4"),
        "n4a" => dimension("N4A"),
        "n4d" => dimension("N4D"),
        "x4" => dimension("X4"),
        "x5" => dimension("X5"),
        "z3" => dimension("Z3"),
        "z4d" => dimension("Z4D"),
        "z4m" => dimension("Z4M"),
        "a2" | "a3" | "a4" | "a4x" | "a5x" | "g2" | "g4" => return Ok(None),
        _ => return Err(sdk(Provider::Google, "identify the Compute Engine CPU quota")(format!("no quota mapping for {series}"))),
    };
    Ok(Some(pool))
}

fn gpu_pool(series: &str, sku: &str, gpus: u32) -> Result<Option<Pool>, VendorsError> {
    let dimension = |name| Pool::Family(Family { metric: "gpus_per_gpu_family", dimension: "gpu_family", name });
    let pool = match (series, gpus) {
        (_, 0) => return Ok(None),
        ("a2", _) if sku.starts_with("a2-ultragpu-") => Pool::Legacy(Metric::NvidiaA10080GbGpus),
        ("a2", _) => Pool::Legacy(Metric::NvidiaA100Gpus),
        ("a3", _) if sku.starts_with("a3-megagpu-") => dimension("NVIDIA_H100_MEGA"),
        ("a3", _) if sku.starts_with("a3-highgpu-") || sku.starts_with("a3-edgegpu-") => dimension("NVIDIA_H100"),
        ("g2", _) => dimension("NVIDIA_L4"),
        ("g4", _) => dimension("NVIDIA_RTX_PRO_6000"),
        _ => return Err(sdk(Provider::Google, "identify the Compute Engine GPU quota")(format!("no standard provisioning quota for {sku}"))),
    };
    Ok(Some(pool))
}

fn recorded(rows: &[google_cloud_compute_v1::model::Quota], metric: &Metric, scope: &str, required: u64) -> Option<Result<Quota, VendorsError>> {
    let row = rows.iter().find(|row| row.metric.as_ref() == Some(metric))?;
    let name = metric.name().unwrap_or_default();
    let used = row.usage.and_then(|usage| usage.ceil().to_u64());
    let limit = row.limit.and_then(|limit| limit.to_u64());
    Some(match (used, limit) {
        (Some(used), Some(limit)) => Ok(Quota { scope: scope.to_owned(), name: name.to_owned(), used, limit, required }),
        (used, limit) => {
            let evidence = match (used, limit) {
                (Some(used), _) => format!("usage is {used}, limit unreported"),
                (_, Some(limit)) => format!("limit is {limit}, usage unreported"),
                _ => "limit and usage unreported".to_owned(),
            };
            Err(sdk(Provider::Google, "read a Compute Engine quota")(format!("{scope} {name} {evidence}")))
        }
    })
}

async fn family_quota(credential: Credentials, project: &str, region: &str, family: Family, required: u64) -> Result<Quota, VendorsError> {
    let Family { metric, dimension, name } = family;
    let provider = Provider::Google;
    let client = MetricService::builder().with_credentials(credential).build().await.map_err(sdk(provider, "open the Cloud Monitoring client"))?;
    let now = jiff::Timestamp::now();
    let start = now - SignedDuration::from_secs(60 * 2 + 150);
    let timestamp = |time: jiff::Timestamp| Timestamp::new(time.as_second(), time.subsec_nanosecond()).map_err(sdk(provider, "convert the quota sample time"));
    let interval = TimeInterval::new().set_start_time(timestamp(start)?).set_end_time(timestamp(now)?);
    let resource = format!("projects/{project}");
    let scope = format!("google/{project}/{region}");
    let read = async |measurement: &str| {
        let filter = format!(
            "project={project:?} AND resource.type=\"compute.googleapis.com/Location\" AND resource.labels.location={region:?} \
             AND metric.type=\"compute.googleapis.com/quota/{metric}/{measurement}\" AND metric.labels.{dimension}={name:?}",
        );
        let rows = client
            .list_time_series()
            .set_name(&resource)
            .set_filter(filter)
            .set_interval(interval.clone())
            .set_view(TimeSeriesView::Full)
            .by_item()
            .into_stream()
            .try_collect::<Vec<_>>()
            .await
            .map_err(sdk(provider, "read Compute Engine family quota metrics"))?;
        let samples = rows
            .into_iter()
            .filter_map(|mut row| {
                let limit_name = row.metric.as_mut()?.labels.remove("limit_name")?;
                let newest = row
                    .points
                    .into_iter()
                    .filter_map(|point| {
                        let time = point.interval?.end_time?;
                        let value = u64::try_from(*point.value?.int64_value()?).ok()?;
                        Some(((time.seconds(), time.nanos()), value))
                    })
                    .max_by_key(|(time, _)| *time)?;
                Some((limit_name, newest))
            })
            .into_group_map()
            .into_iter()
            .filter_map(|(limit_name, values)| values.into_iter().max_by_key(|(time, _)| *time).map(|(_, value)| (limit_name, value)))
            .collect::<BTreeMap<_, _>>();
        Ok::<_, VendorsError>(samples)
    };
    let (limits, usage) = future::join(read("limit"), read("usage")).await;
    let matched = limits.as_ref().ok().zip(usage.as_ref().ok()).and_then(|(limits, usage)| {
        let (limit_name, limit) = limits.iter().exactly_one().ok()?;
        let (usage_name, used) = usage.iter().exactly_one().ok()?;
        (limit_name == usage_name).then_some((limit_name, *limit, *used))
    });
    if let Some((limit_name, limit, used)) = matched {
        return Ok(Quota { scope, name: format!("{metric}/{name}/{limit_name}"), used, limit, required });
    }
    let describe = |values: Result<BTreeMap<String, u64>, VendorsError>| match values {
        Ok(values) if values.is_empty() => "no recent observation".to_owned(),
        Ok(values) => values.into_iter().map(|(limit, value)| format!("{limit} {value}")).join(", "),
        Err(error) => error.to_string(),
    };
    Err(sdk(provider, "match the Compute Engine family quota")(format!("{scope} {metric}/{name}, limit {}, usage {}", describe(limits), describe(usage))))
}

pub(crate) async fn specification(credential: Credentials, project: &str, zone: &str, name: &str) -> Result<Option<MachineType>, VendorsError> {
    let provider = Provider::Google;
    let types = MachineTypes::builder().with_credentials(credential).build().await.map_err(sdk(provider, "open the Machine Types client"))?;
    match types.get().set_project(project).set_zone(zone).set_machine_type(name).send().await {
        Err(error) if error.http_status_code() == Some(StatusCode::NOT_FOUND.as_u16()) => Ok(None),
        response => response.map(Some).map_err(sdk(provider, "read the Compute Engine machine type")),
    }
}

pub(crate) fn hardware(found: &MachineType) -> Hardware {
    Hardware {
        vcpus: found.guest_cpus.and_then(|count| u32::try_from(count).ok()).filter(|&count| count > 0),
        memory_bytes: found.memory_mb.and_then(|mib| u64::try_from(mib).ok()?.checked_mul(MIB)).filter(|&bytes| bytes > 0),
        gpus: found.accelerators.iter().try_fold(0_u32, |total, unit| total.checked_add(unit.guest_accelerator_count?.try_into().ok()?)),
        architectures: found
            .architecture
            .iter()
            .filter_map(|arch| match arch {
                Architecture::Arm64 => Some(Arch::ARM64),
                Architecture::X8664 => Some(Arch::Amd64),
                Architecture::Unspecified => None,
                other => other.name().map(|name| Arch::from(name.to_ascii_lowercase().as_str())),
            })
            .collect(),
        ..Hardware::default()
    }
}

pub(super) async fn observe(machine: &Compute, credential: Credentials) -> Result<Offering, VendorsError> {
    let provider = Provider::Google;
    let machine_type = specification(credential.clone(), &machine.project, &machine.zone, &machine.machine_type);
    let zone = async {
        let zones = Zones::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Zones client"))?;
        zones.get().set_project(&machine.project).set_zone(&machine.zone).send().await.map_err(sdk(provider, "read the Compute Engine zone"))
    };
    let project = async {
        let projects = Projects::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Projects client"))?;
        projects.get().set_project(&machine.project).send().await.map_err(sdk(provider, "read project-wide quotas"))
    };
    let (machine_type, zone, project) = future::join3(machine_type, zone, project).await;
    let region = zone.as_ref().ok().and_then(|zone| zone.region.as_deref()).and_then(|name| name.rsplit('/').next());
    let region = region.filter(|name| !name.is_empty());
    let location = Location::Zone { region: region.map(str::to_owned) };
    let id = zone.as_ref().ok().and_then(|zone| zone.name.clone()).unwrap_or_else(|| machine.zone.clone());
    let Some(found) = machine_type? else {
        zone?;
        return Ok(Offering {
            provider,
            sku: machine.machine_type.clone(),
            vcpus: None,
            sustained_vcpus: None,
            catalog_free_tier_eligible: None,
            memory_bytes: None,
            gpus: None,
            architectures: Vec::new(),
            quotas: Vec::new(),
            unresolved: Vec::new(),
            storage: None,
            places: [Place { location, id, availability: Availability::Unavailable }].into(),
            prices: Vec::new(),
            pricing_unresolved: Vec::new(),
        });
    };
    let sku = found.name.as_deref().unwrap_or(&machine.machine_type);
    let series = sku.split_once('-').map_or(sku, |(series, _)| series);
    let cpu = cpu_pool(series);
    let Hardware { vcpus, memory_bytes, gpus, architectures, .. } = hardware(&found);
    let gpus = match (found.accelerators.as_slice(), &cpu) {
        ([], Ok(None)) => None,
        _ => gpus,
    };
    let storage = found.bundled_local_ssds.as_ref().and_then(|disks| {
        let count = u64::try_from(disks.partition_count?).ok()?;
        let per_disk = match (series, sku.ends_with("-metal")) {
            ("a5x", _) => 12_000,
            ("a4x", _) | ("c4" | "c4d", true) | ("z3", false) => 3_000,
            ("z3", true) => 6_000,
            ("z4d", false) => 3_500,
            ("z4d", true) => 7_000,
            ("z4m", _) => 14_000,
            _ => 375,
        };
        count.checked_mul(per_disk)?.checked_mul(GIB).map(Storage::Local)
    });
    let catalog_free_tier_eligible = region.map(|region| sku == "e2-micro" && matches!(region, "us-west1" | "us-central1" | "us-east1"));
    let on_demand = match (series, gpus) {
        ("a4" | "a4x" | "a5x", _) => Some(false),
        ("a3", _) if sku.starts_with("a3-ultragpu-") => Some(false),
        ("a3", gpus) if sku.starts_with("a3-highgpu-") => gpus.filter(|count| *count > 0).map(|count| count == 8),
        (_, Some(1..)) if cpu.is_err() => None,
        _ => Some(true),
    };
    let state = found.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref());
    let availability = match (zone.as_ref().ok().and_then(|zone| zone.status.as_ref()), state, on_demand) {
        (_, _, Some(false)) | (Some(Status::Down), _, _) | (_, Some(State::Obsolete | State::Deleted), _) => Availability::Unavailable,
        (Some(Status::Up), None | Some(State::Active | State::Deprecated), Some(true)) => Availability::Offered,
        _ => Availability::Unconfirmed,
    };
    let sustained_vcpus = match sku {
        "e2-micro" => Some(Decimal::new(25, 2)),
        "e2-small" | "g1-small" => Some(Decimal::new(5, 1)),
        "e2-medium" => Some(Decimal::ONE),
        "f1-micro" => Some(Decimal::new(2, 1)),
        _ => None,
    };
    let project_name = project.as_ref().ok().and_then(|project| project.name.as_deref()).filter(|name| !name.is_empty());
    let global_cpus = vcpus.filter(|_| !matches!(&cpu, Ok(None)));
    let global = project.as_ref().ok().zip(project_name).filter(|_| availability != Availability::Unavailable).into_iter().flat_map(|(project, project_name)| {
        let scope = format!("google/{project_name}");
        [global_cpus.map(|cpus| (Metric::CpusAllRegions, u64::from(cpus))), gpus.filter(|gpus| *gpus > 0).map(|gpus| (Metric::GpusAllRegions, u64::from(gpus)))]
            .into_iter()
            .flatten()
            .filter_map(move |(metric, required)| recorded(&project.quotas, &metric, &scope, required))
    });
    let regional = async {
        let project_name = project_name.ok_or_else(|| sdk(provider, "identify the Compute Engine quota project")("the provider did not confirm the canonical project ID"))?;
        let region = region.ok_or_else(|| sdk(provider, "identify the Compute Engine zone's region")("the provider did not report a region"))?;
        let client = Regions::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Regions client"))?;
        let response = client.get().set_project(project_name).set_region(region).send().await.map_err(sdk(provider, "read regional quotas"))?;
        let scope = format!("google/{project_name}/{region}");
        let legacy = |metric: &Metric, required| {
            recorded(&response.quotas, metric, &scope, required)
                .unwrap_or_else(|| Err(sdk(provider, "read a regional Compute Engine quota")(format!("{scope} did not report {}", metric.name().unwrap_or_default()))))
        };
        let cpus = vcpus.ok_or_else(|| sdk(provider, "read the Compute Engine vCPU count")("the machine type did not report the count"));
        let requirements = [
            cpu.and_then(|pool| pool.map(|pool| cpus.map(|cpus| (pool, cpus))).transpose()),
            gpus.ok_or_else(|| sdk(provider, "read the Compute Engine accelerator count")("the machine type did not report the count"))
                .and_then(|gpus| gpu_pool(series, sku, gpus).map(|pool| pool.map(|pool| (pool, gpus)))),
        ];
        let instance = legacy(&Metric::Instances, 1);
        let quotas = future::join_all(requirements.into_iter().map(async |requirement| {
            let Some((pool, required)) = requirement? else { return Ok(None) };
            let required = u64::from(required);
            match pool {
                Pool::Legacy(metric) => legacy(&metric, required).map(Some),
                Pool::Family(family) => family_quota(credential.clone(), project_name, region, family, required).await.map(Some),
            }
        }))
        .await;
        Ok::<_, VendorsError>(core::iter::once(instance).chain(quotas.into_iter().filter_map(Result::transpose)).collect::<Vec<_>>())
    };
    let regional = match availability {
        Availability::Offered | Availability::Listed | Availability::Unconfirmed => regional.await,
        Availability::Unavailable => Ok(Vec::new()),
    };
    let (quotas, failures): (Vec<_>, Vec<_>) = global.chain(regional.unwrap_or_else(|error| vec![Err(error)])).partition_result();
    let unresolved = zone
        .as_ref()
        .err()
        .into_iter()
        .chain(project.as_ref().err())
        .chain(&failures)
        .map(ToString::to_string)
        .chain(match on_demand {
            Some(false) => Some(format!("{sku} does not support standard on-demand provisioning")),
            None => Some(format!("The published machine family and observed GPU count did not establish {sku}'s on-demand eligibility")),
            Some(true) => None,
        })
        .collect();
    Ok(Offering {
        provider,
        sku: sku.to_owned(),
        vcpus,
        sustained_vcpus,
        catalog_free_tier_eligible,
        memory_bytes,
        gpus,
        architectures,
        quotas,
        unresolved,
        storage,
        places: [Place { location, id, availability }].into(),
        prices: Vec::new(),
        pricing_unresolved: vec!["Compute Engine's machine type does not identify Cloud Billing SKUs for this configuration".to_owned()],
    })
}
