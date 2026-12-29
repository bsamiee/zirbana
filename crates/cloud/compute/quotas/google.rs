use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, future, stream, stream::BoxStream};
use google_cloud_api_cloudquotas_v1::client::CloudQuotas;
use google_cloud_api_cloudquotas_v1::model::{DimensionsInfo, QuotaInfo};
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
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Order, Quota, QuotaScope, Reservation};
use crate::disks;
use crate::machines::Size;
use crate::machines::google::PROVIDER;
use crate::offers::google::{STANDARD_DISK, bundled_gibibytes, chips, hardware, machine_type};

// --- [TYPES] ---------------------------------------------------------------------------

struct Demand {
    everywhere: &'static str,
    regional: Option<String>,
    family: Family,
}

struct Family {
    metric: &'static str,
    name: String,
    count: Option<u64>,
}

struct Usage {
    scope: QuotaScope,
    rows: Vec<model::Quota>,
    observed: Timestamp,
}

impl Usage {
    async fn read(project: &Project, region: Option<&str>, observed: Timestamp) -> Result<Self, ProviderError> {
        let rows = match region {
            None => project.client.open(Projects::builder()).await?.get().set_project(&project.id).send().await.map(|project| project.quotas),
            Some(region) => project.client.open(Regions::builder()).await?.get().set_project(&project.id).set_region(region).send().await.map(|region| region.quotas),
        };
        let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: region.map(str::to_owned) };
        Ok(Self { scope, rows: rows.map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine quotas"))?, observed })
    }

    fn find(&self, metric: &str, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
        let row = self.rows.iter().find(|row| row.metric.as_ref().and_then(Metric::name) == Some(metric))?;
        Some(self.scope.quota(metric, row.usage.and_then(|usage| usage.ceil().to_u64()), row.limit.and_then(|limit| limit.to_u64()), required, self.observed))
    }

    fn quota(&self, metric: &str, required: Option<u64>) -> Result<Quota, ProviderError> {
        self.find(metric, required).unwrap_or_else(|| Err(ProviderError::sdk(PROVIDER, "read the Compute Engine quotas")(format!("{} lists no {metric}", self.scope))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Project {
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let quotas = match order {
                Order::Machine(size) => machine_quotas(self, size.name(PROVIDER)?, at).await?,
                Order::Disk(disk) => disk_quotas(&Usage::read(self, Some(self.region()?), at).await?, disk)?,
                Order::Snapshot => vec![Usage::read(self, None, at).await?.quota("SNAPSHOTS", Some(1))],
                Order::Image => vec![Usage::read(self, None, at).await?.quota("IMAGES", Some(1))],
                Order::Address(_) => vec![Usage::read(self, Some(self.region()?), at).await?.quota("STATIC_ADDRESSES", Some(1))],
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let rows = async {
            let reservations = self.client.open(Reservations::builder()).await?;
            let rows = items(reservations.list().set_project(&self.id).set_zone(zone).by_item()).try_collect::<Vec<_>>().await;
            rows.map_err(ProviderError::sdk(PROVIDER, "observe available Compute Engine reservation slots"))
        };
        let (machine, rows) = future::join(machine_type(self, zone, name), rows).await;
        let machine = machine?.unwrap_or_default();
        let expected = card_counts(machine.accelerators.iter().map(|unit| (unit.guest_accelerator_type.as_deref(), unit.guest_accelerator_count)));
        let disks = machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count?.try_into().ok()).unwrap_or(0);
        let open = rows?.into_iter().filter_map(|row| {
            let slots = row.specific_reservation?;
            let configuration = slots.instance_properties?;
            let applicable = row.status == Some(reservation::Status::Ready)
                && row.specific_reservation_required != Some(true)
                && configuration.machine_type.as_deref() == Some(name)
                && card_counts(configuration.guest_accelerators.iter().map(|unit| (unit.accelerator_type.as_deref(), unit.accelerator_count))) == expected
                && configuration.local_ssds.len() == disks
                && configuration.min_cpu_platform.is_none()
                && row.resource_policies.is_empty()
                && matches!(row.confidential_compute_type, None | Some(reservation::ConfidentialComputeType::Unspecified));
            let available = u32::try_from(slots.assured_count?.saturating_sub(slots.in_use_count?)).unwrap_or_default();
            applicable.then_some(Reservation { id: row.name?, account: self.id.clone(), zone: zone.to_owned(), available, observed })
        });
        Ok(open.collect())
    }
}

fn disk_quotas(regional: &Usage, disk: disks::Request<'_>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str());
    let (pools, copies): (&[_], u64) = match kind {
        "pd-standard" => (&["DISKS_TOTAL_GB"], 1),
        "pd-balanced" | "pd-ssd" | "pd-extreme" => (&["SSD_TOTAL_GB"], 1),
        "hyperdisk-balanced" => (&["HDB_TOTAL_GB"], 1),
        "hyperdisk-balanced-high-availability" => (&["HDB_TOTAL_GB"], 2),
        "hyperdisk-extreme" => (&["HDX_TOTAL_GB", "SSD_TOTAL_GB"], 1),
        "hyperdisk-ml" => (&["HDML_TOTAL_GB"], 1),
        "hyperdisk-throughput" => (&["HDT_TOTAL_GB", "DISKS_TOTAL_GB"], 1),
        _ => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("no quota is known for this kind of disk"))),
    };
    let gibibytes = PROVIDER.gibibytes::<u64>(disk.bytes)?.checked_mul(copies);
    let iops = disk.kind.and_then(|settings| settings.iops).filter(|_| kind == "pd-extreme");
    let rate = iops.map(|iops| regional.quota("PD_EXTREME_TOTAL_PROVISIONED_IOPS", Some(iops.get().into())));
    Ok(pools.iter().map(|metric| regional.quota(metric, gibibytes)).chain(rate).collect())
}

// --- [MACHINES]

async fn machine_quotas(project: &Project, name: &str, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (zone, region) = (zone_of(project, project.location())?, project.region()?);
    let (machine, everywhere, regional) = Box::pin(future::join3(machine_type(project, zone, name), Usage::read(project, None, at), Usage::read(project, Some(region), at))).await;
    let machine = machine?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
    let Demand { everywhere: metric, regional: pool, family } = demand(&machine);
    let everywhere = everywhere.map(|usage| usage.find(metric, family.count)).transpose().map(Result::flatten);
    let (instances, pooled, unpooled) = match regional {
        Err(error) => (Some(Err(error)), None, None),
        Ok(usage) => {
            let pooled = pool.and_then(|pool| usage.find(&pool, family.count));
            let unpooled = pooled.is_none().then_some(family);
            (usage.find("INSTANCES", Some(1)), pooled, unpooled)
        }
    };
    let bundled = bundled_gibibytes(&machine);
    let has_disk_quota = machine.accelerators.is_empty() && bundled != Some(0);
    let disks = has_disk_quota.then(|| Family { metric: "local_ssd_total_storage_per_vm_family", name: series(name), count: bundled });
    let measured = future::join_all(unpooled.into_iter().chain(disks).map(|demand| family_quotas(project, [region, zone], demand, at))).await;
    let measured = measured.into_iter().flat_map(|quotas| quotas.unwrap_or_else(|error| vec![Err(error)]));
    let reservable = |quota| Quota { counts_reservations: true, ..quota };
    Ok(everywhere.into_iter().map_ok(reservable).chain(instances).chain(pooled.into_iter().chain(measured).map_ok(reservable)).collect())
}

fn series(name: &str) -> String { name.split('-').next().unwrap_or_default().to_ascii_uppercase() }

fn demand(machine: &MachineType) -> Demand {
    let size = machine.name.as_deref().unwrap_or_default();
    let series = series(size);
    let card = machine.accelerators.iter().filter_map(|unit| unit.guest_accelerator_type.as_deref()).find(|kind| kind.starts_with("nvidia-"));
    match (chips(size), card) {
        (Some(chips), _) => {
            let regional = match series.as_str() {
                "CT4P" => Some("TPU_PODSLICE_V4".to_owned()),
                "CT5L" => Some("TPU_LITE_DEVICE_V5".to_owned()),
                "CT5LP" => Some("TPU_LITE_PODSLICE_V5".to_owned()),
                _ => None,
            };
            Demand { everywhere: "GPUS_ALL_REGIONS", regional, family: Family { metric: "tpus_per_tpu_family", name: series, count: Some(chips.into()) } }
        }
        (None, Some(card)) => {
            let regional = match card {
                "nvidia-tesla-a100" => Some("NVIDIA_A100_GPUS".to_owned()),
                "nvidia-a100-80gb" => Some("NVIDIA_A100_80GB_GPUS".to_owned()),
                _ => None,
            };
            let name = card.split('-').filter(|word| !word.ends_with("gb")).join("_").to_ascii_uppercase();
            Demand { everywhere: "GPUS_ALL_REGIONS", regional, family: Family { metric: "gpus_per_gpu_family", name, count: hardware(machine).gpus.map(u64::from) } }
        }
        (None, None) => {
            let regional = match series.as_str() {
                "N1" if ["-megamem-", "-ultramem-"].iter().any(|shape| size.contains(shape)) => "M1_CPUS".to_owned(),
                "CUSTOM" | "E2" | "F1" | "G1" | "N1" => "CPUS".to_owned(),
                _ => format!("{series}_CPUS"),
            };
            let name = if series == "M4N" { "M4".to_owned() } else { series };
            let count = machine.guest_cpus.and_then(|count| count.try_into().ok());
            Demand { everywhere: "CPUS_ALL_REGIONS", regional: Some(regional), family: Family { metric: "cpus_per_vm_family", name, count } }
        }
    }
}

// --- [FAMILIES]

async fn family_quotas(project: &Project, places: [&str; 2], Family { metric, name, count }: Family, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (limits, usage) = future::join(limits(project), family_usage(project, places, metric, &name, at)).await;
    let (limits, usage) = (limits?, usage?);
    let is_ours = |info: &&DimensionsInfo| {
        let is_of_family = info.dimensions.iter().all(|(dimension, value)| match dimension.as_str() {
            "region" | "zone" => places.contains(&value.as_str()),
            _ => value.eq_ignore_ascii_case(&name),
        });
        is_of_family && (info.applicable_locations.is_empty() || info.applicable_locations.iter().any(|location| places.contains(&location.as_str())))
    };
    let limits = limits.iter().filter(|quota| quota.metric.strip_prefix("compute.googleapis.com/") == Some(metric));
    let precedence = |info: &&DimensionsInfo| (["region", "zone"].iter().any(|place| info.dimensions.contains_key(*place)), info.dimensions.len());
    let limits = limits.filter_map(|quota| Some((&quota.quota_id, quota.dimensions_infos.iter().filter(is_ours).max_by_key(precedence)?.details.as_ref()?.value))).collect::<Vec<_>>();
    let [region, _] = places;
    (!limits.is_empty()).ok_or_else(|| ProviderError::sdk(PROVIDER, "read the limit of a machine family")(format!("Cloud Quotas lists no {metric} of {name} in {region}")))?;
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    let limited = limits.into_iter().filter_map(|(id, limit)| Some((id, u64::try_from(limit).ok()?)));
    let quotas = limited.map(|(id, limit)| {
        let (seconds, used) = usage.get(id).copied().unwrap_or((at.as_second(), 0));
        scope.quota(&format!("{metric}/{name}"), used.try_into().ok(), Some(limit), count, Timestamp::from_second(seconds).unwrap_or(at))
    });
    Ok(quotas.collect())
}

async fn limits(project: &Project) -> Result<Arc<[QuotaInfo]>, ProviderError> {
    let read = async || {
        let quotas = project.client.open(CloudQuotas::builder()).await?;
        let request = quotas.list_quota_infos().set_parent(format!("projects/{}/locations/global/services/compute.googleapis.com", project.id)).by_item();
        items(request).try_collect::<Vec<_>>().await.map(Arc::from).map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine limits of Cloud Quotas"))
    };
    project.client.cache.get(&project.id, read).await
}

async fn family_usage(project: &Project, [region, zone]: [&str; 2], metric: &str, family: &str, at: Timestamp) -> Result<HashMap<String, (i64, i64)>, ProviderError> {
    let metrics = project.client.open(MetricService::builder()).await?;
    let label = metric.split_once("_per_").map_or(metric, |(_, label)| label);
    let filter = format!(
        "project={:?} AND resource.type=\"compute.googleapis.com/Location\" AND resource.labels.location=one_of({region:?},{zone:?}) \
         AND metric.type=\"compute.googleapis.com/quota/{metric}/usage\" AND metric.labels.{label}=one_of({family:?},{:?})",
        project.id,
        family.to_ascii_lowercase()
    );
    let sampled = |time: Timestamp| google_cloud_wkt::Timestamp::clamp(time.as_second(), time.subsec_nanosecond());
    let interval = TimeInterval::new().set_start_time(sampled(at - SignedDuration::from_hours(24))).set_end_time(sampled(at));
    let request = metrics.list_time_series().set_name(format!("projects/{}", project.id)).set_filter(filter).set_interval(interval).set_view(TimeSeriesView::Full).by_item();
    let rows = items(request).try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "read the use of a machine family"))?;
    let counts = rows.into_iter().filter_map(|row| {
        let latest = row.points.into_iter().filter_map(|point| Some((point.interval?.end_time?.seconds(), *point.value?.int64_value()?))).max()?;
        Some((row.metric?.labels.remove("limit_name")?, latest))
    });
    Ok(counts.into_grouping_map().max())
}

// --- [RESERVATIONS]

fn card_counts<'spec>(cards: impl IntoIterator<Item = (Option<&'spec str>, Option<i32>)>) -> HashMap<Option<&'spec str>, i32> {
    let cards = cards.into_iter().map(|(kind, count)| (kind.and_then(|kind| kind.rsplit('/').next()), count.unwrap_or_default()));
    cards.filter(|(_, count)| *count > 0).into_grouping_map().sum()
}
