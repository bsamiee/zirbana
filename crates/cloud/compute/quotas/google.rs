use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{TryStreamExt, future};
use google_cloud_compute_v1::client::{Projects, Regions, Reservations};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::quota::Metric;
use google_cloud_compute_v1::model::{MachineType, reservation};
use google_cloud_monitoring_v3::client::MetricService;
use google_cloud_monitoring_v3::model::TimeInterval;
use google_cloud_monitoring_v3::model::list_time_series_request::TimeSeriesView;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::compute_engine::{region_of, zone_of};
use zirbana_accounts::google::{Project, items};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::google::PROVIDER;
use crate::offers::google::{custom_machine_type, machine_type};

// --- [TYPES] ---------------------------------------------------------------------------

struct Demand {
    pool: String,
    metric: &'static str,
    dimension: &'static str,
    family: String,
    count: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Project {
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (client, account, name, zone) = (&self.client, &self.id, size.name(PROVIDER)?, zone_of(self, self.location())?);
        let region = region_of(self, self.location())?;
        let machine = machine_type(self, zone, name).await?.or_else(|| custom_machine_type(name)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
        let everywhere = async { client.open(Projects::builder()).await?.get().set_project(account).send().await.map_err(ProviderError::sdk(PROVIDER, "read project-wide quotas")) };
        let regional = async { client.open(Regions::builder()).await?.get().set_project(account).set_region(region).send().await.map_err(ProviderError::sdk(PROVIDER, "read regional quotas")) };
        let (everywhere, regional) = future::join(everywhere, regional).await;
        let (everywhere, regional) = (everywhere?, regional?);
        let demands = demands(&machine)?;
        let total = demands.iter().map(|demand| demand.count).sum();
        let all_regions = if machine.accelerators.is_empty() { "CPUS_ALL_REGIONS" } else { "GPUS_ALL_REGIONS" };
        let within = |place: Option<&str>| QuotaScope { account: account.clone(), region: place.map(str::to_owned) };
        let standing = [recorded(&everywhere.quotas, all_regions, within(None), total), recorded(&regional.quotas, "INSTANCES", within(Some(region)), Some(1))];
        let pooled = future::join_all(demands.into_iter().map(async |demand| match recorded(&regional.quotas, &demand.pool, within(Some(region)), demand.count) {
            Some(quota) => quota,
            None => family_quota(self, within(Some(region)), region, demand, at).await,
        }));
        Ok(standing.into_iter().flatten().chain(pooled.await).collect())
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let accelerators = machine_type(self, zone, name).await?.map_or_default(|machine| machine.accelerators);
        let reservations = self.client.open(Reservations::builder()).await?;
        let rows = items(reservations.list().set_project(&self.id).set_zone(zone).by_item()).try_collect::<Vec<_>>().await;
        let rows = rows.map_err(ProviderError::sdk(PROVIDER, "observe available Compute Engine reservation slots"))?;
        let expected = card_counts(accelerators.iter().map(|unit| (unit.guest_accelerator_type.as_deref(), unit.guest_accelerator_count)));
        let open = rows.into_iter().filter_map(|row| {
            let held = row.specific_reservation?;
            let configuration = held.instance_properties?;
            let applicable = row.status == Some(reservation::Status::Ready)
                && row.specific_reservation_required != Some(true)
                && configuration.machine_type.as_deref() == Some(name)
                && card_counts(configuration.guest_accelerators.iter().map(|unit| (unit.accelerator_type.as_deref(), unit.accelerator_count))) == expected
                && configuration.local_ssds.is_empty()
                && configuration.min_cpu_platform.is_none()
                && row.resource_policies.is_empty()
                && matches!(row.confidential_compute_type, None | Some(reservation::ConfidentialComputeType::Unspecified));
            let available = u32::try_from(held.assured_count?.saturating_sub(held.in_use_count?)).unwrap_or_default();
            applicable.then_some(Reservation { id: row.name?, account: self.id.clone(), zone: zone.to_owned(), available, observed })
        });
        Ok(open.collect())
    }
}

fn demands(machine: &MachineType) -> Result<Vec<Demand>, ProviderError> {
    let name = machine.name.as_deref().unwrap_or_default();
    if machine.accelerators.is_empty() {
        let series = name.split('-').next().unwrap_or_default().to_ascii_uppercase();
        let (pool, family) = match series.as_str() {
            "N1" | "E2" | "F1" | "G1" | "CUSTOM" => ("CPUS".to_owned(), series),
            "M4N" => ("M4_CPUS".to_owned(), "M4".to_owned()),
            _ => (format!("{series}_CPUS"), series),
        };
        return Ok(vec![Demand { pool, metric: "cpus_per_vm_family", dimension: "vm_family", family, count: machine.guest_cpus.and_then(|count| count.try_into().ok()) }]);
    }
    let cards = machine.accelerators.iter().map(|unit| {
        let kind = unit.guest_accelerator_type.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the accelerators of {name}")))?;
        let model = kind.replace("-tesla-", "-").replace('-', "_").to_ascii_uppercase();
        let family = model.rsplit_once('_').filter(|(_, memory)| memory.ends_with("GB")).map_or(model.as_str(), |(family, _)| family).to_owned();
        Ok(Demand { pool: format!("{model}_GPUS"), metric: "gpus_per_gpu_family", dimension: "gpu_family", family, count: unit.guest_accelerator_count.and_then(|count| count.try_into().ok()) })
    });
    cards.collect()
}

fn recorded(rows: &[model::Quota], name: &str, scope: QuotaScope, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
    let row = rows.iter().find(|row| row.metric.as_ref().and_then(Metric::name) == Some(name))?;
    let (used, limit) = (row.usage.and_then(|usage| usage.ceil().to_u64()), row.limit.and_then(|limit| limit.to_u64()));
    Some(Quota { scope, name: name.to_owned(), used, limit, required, observed: None }.complete(PROVIDER))
}

async fn family_quota(project: &Project, scope: QuotaScope, region: &str, demand: Demand, at: Timestamp) -> Result<Quota, ProviderError> {
    let Demand { metric, dimension, family, count: required, .. } = demand;
    let metrics = project.client.open(MetricService::builder()).await?;
    let sampled = |time: Timestamp| google_cloud_wkt::Timestamp::clamp(time.as_second(), time.subsec_nanosecond());
    let interval = TimeInterval::new().set_start_time(sampled(at - SignedDuration::from_mins(20))).set_end_time(sampled(at));
    let read = async |measurement: &str| {
        let filter = format!(
            "project={:?} AND resource.type=\"compute.googleapis.com/Location\" AND resource.labels.location={region:?} \
             AND metric.type=\"compute.googleapis.com/quota/{metric}/{measurement}\" AND metric.labels.{dimension}={family:?}",
            project.id
        );
        let listed = metrics.list_time_series().set_name(format!("projects/{}", project.id)).set_filter(filter).set_interval(interval.clone()).set_view(TimeSeriesView::Full).by_item();
        let rows = items(listed).try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "read Compute Engine family quota metrics"))?;
        let counts = rows.into_iter().filter_map(|row| {
            let latest = row.points.into_iter().filter_map(|point| Some((point.interval?.end_time?.seconds(), u64::try_from(*point.value?.int64_value()?).ok()?))).max()?;
            Some((row.metric?.labels.remove("limit_name")?, latest))
        });
        Ok::<_, ProviderError>(counts.into_grouping_map().max().into_iter().map(|(limit_name, (_, value))| (limit_name, value)).collect::<Vec<_>>())
    };
    let (limits, usage) = future::join(read("limit"), read("usage")).await;
    match (limits?.as_slice(), usage?.as_slice()) {
        ([(name, limit)], [(counted, used)]) if name == counted =>
            Quota { scope, name: format!("{metric}/{family}/{name}"), used: Some(*used), limit: Some(*limit), required, observed: Some(at) }.complete(PROVIDER),
        (limits, usage) => Err(ProviderError::sdk(PROVIDER, "match the Compute Engine family quota")(format!("{scope} {metric}/{family} has limits {limits:?} and usage {usage:?}"))),
    }
}

fn card_counts<'spec>(cards: impl IntoIterator<Item = (Option<&'spec str>, Option<i32>)>) -> BTreeMap<Option<&'spec str>, i32> {
    let named = cards.into_iter().map(|(kind, count)| (kind.and_then(|kind| kind.rsplit('/').next()), count.unwrap_or_default()));
    named.filter(|(_, count)| *count > 0).into_grouping_map().sum().into_iter().collect()
}
