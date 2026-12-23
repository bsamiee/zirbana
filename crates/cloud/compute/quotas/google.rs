use std::collections::BTreeMap;

use futures::{TryStreamExt, future};
use google_cloud_compute_v1::client::Regions;
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::quota::Metric;
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_monitoring_v3::client::MetricService;
use google_cloud_monitoring_v3::model::TimeInterval;
use google_cloud_monitoring_v3::model::list_time_series_request::TimeSeriesView;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Quota, QuotaScope};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum QuotaMetric {
    Region(Metric),
    Family(Family),
}

pub(crate) struct Family {
    metric: &'static str,
    dimension: &'static str,
    name: String,
}

pub(crate) struct Requirement<'machine> {
    pub series: &'machine str,
    pub machine_type: &'machine str,
    pub vcpus: Option<u32>,
    pub gpus: Option<u32>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn global(project: &model::Project, name: &str, required: &Requirement<'_>, cpu: &Result<Option<QuotaMetric>, ProviderError>) -> Vec<Result<Quota, ProviderError>> {
    let scope = QuotaScope { account: name.to_owned(), region: None };
    let cpus = required.vcpus.filter(|_| !matches!(cpu, Ok(None))).map(|cpus| (Metric::CpusAllRegions, cpus));
    let gpus = required.gpus.filter(|gpus| *gpus > 0).map(|gpus| (Metric::GpusAllRegions, gpus));
    cpus.into_iter().chain(gpus).filter_map(|(metric, count)| recorded(&project.quotas, &metric, &scope, u64::from(count))).collect()
}

pub(crate) async fn regional(
    client: &Client,
    project: &str,
    region: Option<&str>,
    required: &Requirement<'_>,
    cpu: Result<Option<QuotaMetric>, ProviderError>,
    at: Timestamp,
) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let provider = Provider::Google;
    let region = region.ok_or_else(|| ProviderError::sdk(provider, "identify the Compute Engine zone's region")("the provider did not report a region"))?;
    let regions = client.open(async |credentials| Regions::builder().with_credentials(credentials).build().await).await?;
    let response = regions.get().set_project(project).set_region(region).send().await.map_err(ProviderError::sdk(provider, "read regional quotas"))?;
    let scope = QuotaScope { account: project.to_owned(), region: Some(region.to_owned()) };
    let reported = |metric: &Metric, count| {
        recorded(&response.quotas, metric, &scope, count)
            .unwrap_or_else(|| Err(ProviderError::sdk(provider, "read a regional Compute Engine quota")(format!("{scope} did not report {}", metric.name().unwrap_or_default()))))
    };
    let cpus = required.vcpus.ok_or_else(|| ProviderError::sdk(provider, "read the Compute Engine vCPU count")("the machine type did not report the count"));
    let gpus = required.gpus.ok_or_else(|| ProviderError::sdk(provider, "read the Compute Engine accelerator count")("the machine type did not report the count"));
    let requirements = [
        cpu.and_then(|metric| metric.map(|metric| cpus.map(|cpus| (metric, cpus))).transpose()),
        gpus.and_then(|gpus| gpu_metric(required.series, required.machine_type, gpus).map(|metric| metric.map(|metric| (metric, gpus)))),
    ];
    let quotas = future::join_all(requirements.into_iter().map(async |requirement| {
        let Some((metric, count)) = requirement? else { return Ok(None) };
        match metric {
            QuotaMetric::Region(metric) => reported(&metric, u64::from(count)).map(Some),
            QuotaMetric::Family(family) => family_quota(client, project, region, family, u64::from(count), at).await.map(Some),
        }
    }))
    .await;
    Ok(core::iter::once(reported(&Metric::Instances, 1)).chain(quotas.into_iter().filter_map(Result::transpose)).collect())
}

pub(crate) fn cpu_metric(series: &str) -> Result<Option<QuotaMetric>, ProviderError> {
    let dimension = |name: &str| QuotaMetric::Family(Family { metric: "cpus_per_vm_family", dimension: "vm_family", name: name.to_ascii_uppercase() });
    let metric = match series {
        "n1" | "e2" | "f1" | "g1" | "custom" => QuotaMetric::Region(Metric::Cpus),
        "n2" => QuotaMetric::Region(Metric::N2Cpus),
        "n2d" => QuotaMetric::Region(Metric::N2DCpus),
        "t2a" => QuotaMetric::Region(Metric::T2ACpus),
        "t2d" => QuotaMetric::Region(Metric::T2DCpus),
        "c2" => QuotaMetric::Region(Metric::C2Cpus),
        "c2d" => QuotaMetric::Region(Metric::C2DCpus),
        "c3" => QuotaMetric::Region(Metric::C3Cpus),
        "m1" => QuotaMetric::Region(Metric::M1Cpus),
        "m2" => QuotaMetric::Region(Metric::M2Cpus),
        "m3" => QuotaMetric::Region(Metric::M3Cpus),
        "c3d" | "c4" | "c4a" | "c4d" | "c4n" | "h3" | "h4d" | "n4" | "n4a" | "n4d" | "x4" | "x5" | "z3" | "z4d" | "z4m" => dimension(series),
        "m4" | "m4n" => dimension("M4"),
        "a2" | "a3" | "a4" | "a4x" | "a5x" | "g2" | "g4" => return Ok(None),
        _ => return Err(ProviderError::sdk(Provider::Google, "identify the Compute Engine CPU quota")(format!("no quota mapping for {series}"))),
    };
    Ok(Some(metric))
}

fn gpu_metric(series: &str, machine_type: &str, gpus: u32) -> Result<Option<QuotaMetric>, ProviderError> {
    let dimension = |name: &str| QuotaMetric::Family(Family { metric: "gpus_per_gpu_family", dimension: "gpu_family", name: name.to_owned() });
    let metric = match (series, gpus) {
        (_, 0) => return Ok(None),
        ("a2", _) if machine_type.starts_with("a2-ultragpu-") => QuotaMetric::Region(Metric::NvidiaA10080GbGpus),
        ("a2", _) => QuotaMetric::Region(Metric::NvidiaA100Gpus),
        ("a3", _) if machine_type.starts_with("a3-megagpu-") => dimension("NVIDIA_H100_MEGA"),
        ("a3", _) if machine_type.starts_with("a3-highgpu-") || machine_type.starts_with("a3-edgegpu-") => dimension("NVIDIA_H100"),
        ("g2", _) => dimension("NVIDIA_L4"),
        ("g4", _) => dimension("NVIDIA_RTX_PRO_6000"),
        _ => return Err(ProviderError::sdk(Provider::Google, "identify the Compute Engine GPU quota")(format!("no standard provisioning quota for {machine_type}"))),
    };
    Ok(Some(metric))
}

fn recorded(rows: &[model::Quota], metric: &Metric, scope: &QuotaScope, required: u64) -> Option<Result<Quota, ProviderError>> {
    let row = rows.iter().find(|row| row.metric.as_ref() == Some(metric))?;
    let name = metric.name().unwrap_or_default();
    let used = row.usage.and_then(|usage| usage.ceil().to_u64());
    let limit = row.limit.and_then(|limit| limit.to_u64());
    Some(match (used, limit) {
        (Some(used), Some(limit)) => Ok(Quota { scope: scope.clone(), name: name.to_owned(), used, limit, required }),
        (used, limit) => {
            let evidence = match (used, limit) {
                (Some(used), _) => format!("usage is {used}, limit unreported"),
                (_, Some(limit)) => format!("limit is {limit}, usage unreported"),
                _ => "limit and usage unreported".to_owned(),
            };
            Err(ProviderError::sdk(Provider::Google, "read a Compute Engine quota")(format!("{scope} {name} {evidence}")))
        }
    })
}

async fn family_quota(client: &Client, project: &str, region: &str, family: Family, required: u64, at: Timestamp) -> Result<Quota, ProviderError> {
    let Family { metric, dimension, name } = family;
    let provider = Provider::Google;
    let metrics = client.open(async |credentials| MetricService::builder().with_credentials(credentials).build().await).await?;
    let start = at - SignedDuration::from_secs(60 * 20);
    let timestamp = |time: Timestamp| google_cloud_wkt::Timestamp::new(time.as_second(), time.subsec_nanosecond()).map_err(ProviderError::sdk(provider, "convert the quota sample time"));
    let interval = TimeInterval::new().set_start_time(timestamp(start)?).set_end_time(timestamp(at)?);
    let resource = format!("projects/{project}");
    let scope = QuotaScope { account: project.to_owned(), region: Some(region.to_owned()) };
    let read = async |measurement: &str| {
        let filter = format!(
            "project={project:?} AND resource.type=\"compute.googleapis.com/Location\" AND resource.labels.location={region:?} \
             AND metric.type=\"compute.googleapis.com/quota/{metric}/{measurement}\" AND metric.labels.{dimension}={name:?}",
        );
        let rows = metrics
            .list_time_series()
            .set_name(&resource)
            .set_filter(filter)
            .set_interval(interval.clone())
            .set_view(TimeSeriesView::Full)
            .by_item()
            .into_stream()
            .try_collect::<Vec<_>>()
            .await
            .map_err(ProviderError::sdk(provider, "read Compute Engine family quota metrics"))?;
        let samples = rows
            .into_iter()
            .filter_map(|mut row| {
                let limit_name = row.metric.as_mut()?.labels.remove("limit_name")?;
                let (time, value) = row
                    .points
                    .into_iter()
                    .filter_map(|point| {
                        let time = point.interval?.end_time?;
                        Some(((time.seconds(), time.nanos()), point.value))
                    })
                    .max_by_key(|(time, _)| *time)?;
                Some((limit_name, (time, value)))
            })
            .into_group_map()
            .into_iter()
            .filter_map(|(limit_name, values)| {
                let (_, value) = values.into_iter().max_by_key(|(time, _)| *time)?;
                let parsed = u64::try_from(*value?.int64_value()?).ok()?;
                Some((limit_name, parsed))
            })
            .collect::<BTreeMap<_, _>>();
        Ok::<_, ProviderError>(samples)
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
    let describe = |values: Result<BTreeMap<String, u64>, ProviderError>| match values {
        Ok(values) if values.is_empty() => "no recent observation".to_owned(),
        Ok(values) => values.into_iter().map(|(limit, value)| format!("{limit} {value}")).join(", "),
        Err(error) => error.to_string(),
    };
    Err(ProviderError::sdk(provider, "match the Compute Engine family quota")(format!("{scope} {metric}/{name}, limit {}, usage {}", describe(limits), describe(usage))))
}
