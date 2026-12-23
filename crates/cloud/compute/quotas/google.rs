use std::collections::BTreeMap;

use futures::{TryStreamExt, future};
use google_cloud_compute_v1::client::Regions;
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::MachineType;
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

struct Demand {
    pool: String,
    metric: &'static str,
    dimension: &'static str,
    family: String,
    count: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(client: &Client, project: &model::Project, account: &str, region: &str, machine: &MachineType, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let regions = client.open(async |credentials| Regions::builder().with_credentials(credentials).build().await).await?;
    let response = regions.get().set_project(account).set_region(region).send().await.map_err(ProviderError::sdk(Provider::Google, "read regional quotas"))?;
    let (everywhere, scope) = (QuotaScope { account: account.to_owned(), region: None }, QuotaScope { account: account.to_owned(), region: Some(region.to_owned()) });
    let demands = demands(machine)?;
    let total = demands.iter().map(|demand| demand.count).sum();
    let all_regions = if machine.accelerators.is_empty() { "CPUS_ALL_REGIONS" } else { "GPUS_ALL_REGIONS" };
    let standing = recorded(&project.quotas, all_regions, &everywhere, total).into_iter().chain(recorded(&response.quotas, "INSTANCES", &scope, 1));
    let pooled = future::join_all(demands.into_iter().map(async |demand| match recorded(&response.quotas, &demand.pool, &scope, demand.count) {
        Some(quota) => quota,
        None => family_quota(client, account, region, demand, at).await,
    }))
    .await;
    Ok(standing.chain(pooled).collect())
}

fn demands(machine: &MachineType) -> Result<Vec<Demand>, ProviderError> {
    let name = machine.name.as_deref().unwrap_or_default();
    let missing = |field| ProviderError::sdk(Provider::Google, "read the machine type's quota demand")(format!("{name} did not report {field}"));
    if machine.accelerators.is_empty() {
        let count = machine.guest_cpus.and_then(|count| u64::try_from(count).ok()).ok_or_else(|| missing("its vCPU count"))?;
        let series = name.split('-').next().unwrap_or_default().to_ascii_uppercase();
        let (pool, family) = match series.as_str() {
            "N1" | "E2" | "F1" | "G1" | "CUSTOM" => ("CPUS".to_owned(), series),
            "M4N" => ("M4_CPUS".to_owned(), "M4".to_owned()),
            _ => (format!("{series}_CPUS"), series),
        };
        return Ok(vec![Demand { pool, metric: "cpus_per_vm_family", dimension: "vm_family", family, count }]);
    }
    machine
        .accelerators
        .iter()
        .map(|unit| {
            let count = unit.guest_accelerator_count.and_then(|count| u64::try_from(count).ok()).ok_or_else(|| missing("its accelerator count"))?;
            let model = unit.guest_accelerator_type.as_deref().ok_or_else(|| missing("its accelerator type"))?.replace("-tesla-", "-").replace('-', "_").to_ascii_uppercase();
            let family = model.rsplit_once('_').filter(|(_, memory)| memory.ends_with("GB")).map_or(model.as_str(), |(family, _)| family).to_owned();
            Ok(Demand { pool: format!("{model}_GPUS"), metric: "gpus_per_gpu_family", dimension: "gpu_family", family, count })
        })
        .collect()
}

fn recorded(rows: &[model::Quota], name: &str, scope: &QuotaScope, required: u64) -> Option<Result<Quota, ProviderError>> {
    let row = rows.iter().find(|row| row.metric.as_ref().and_then(Metric::name) == Some(name))?;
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

async fn family_quota(client: &Client, project: &str, region: &str, demand: Demand, at: Timestamp) -> Result<Quota, ProviderError> {
    let Demand { metric, dimension, family: name, count: required, .. } = demand;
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
