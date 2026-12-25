use std::collections::HashMap;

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
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Order, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::google::PROVIDER;
use crate::offers::google::{bundled_gibibytes, chips, hardware, machine_type};

// --- [TYPES] ---------------------------------------------------------------------------

struct Demand {
    everywhere: &'static str,
    family: Option<&'static str>,
    name: String,
    count: Option<u64>,
}

struct Recorded {
    scope: QuotaScope,
    rows: Vec<model::Quota>,
}

impl Recorded {
    async fn read(project: &Project, region: Option<&str>) -> Result<Self, ProviderError> {
        let (rows, operation) = match region {
            None => (project.client.open(Projects::builder()).await?.get().set_project(&project.id).send().await.map(|found| found.quotas), "read project-wide quotas"),
            Some(region) => (project.client.open(Regions::builder()).await?.get().set_project(&project.id).set_region(region).send().await.map(|found| found.quotas), "read regional quotas"),
        };
        let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: region.map(str::to_owned) };
        Ok(Self { scope, rows: rows.map_err(ProviderError::sdk(PROVIDER, operation))? })
    }

    fn find(&self, metric: &str, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
        let row = self.rows.iter().find(|row| row.metric.as_ref().and_then(Metric::name) == Some(metric))?;
        Some(self.scope.quota(metric, row.usage.and_then(|usage| usage.ceil().to_u64()), row.limit.and_then(|limit| limit.to_u64()), required))
    }

    fn quota(&self, metric: &str, required: Option<u64>) -> Result<Quota, ProviderError> {
        self.find(metric, required).unwrap_or_else(|| Err(ProviderError::sdk(PROVIDER, "read recorded quotas")(format!("{} lists no {metric}", self.scope))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Project {
    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        match order {
            Order::Machine(size) => Box::pin(machine_quotas(self, size.name(PROVIDER)?, at)).await,
            Order::Disk(disk) => {
                let pools: &[_] = match disk.kind.map_or("pd-standard", |kind| kind.name.as_str()) {
                    "pd-standard" => &["DISKS_TOTAL_GB"],
                    "pd-balanced" | "pd-ssd" => &["SSD_TOTAL_GB"],
                    "hyperdisk-balanced" => &["HDB_TOTAL_GB"],
                    "hyperdisk-extreme" => &["HDX_TOTAL_GB", "SSD_TOTAL_GB"],
                    "hyperdisk-ml" => &["HDML_TOTAL_GB"],
                    "hyperdisk-throughput" => &["HDT_TOTAL_GB", "DISKS_TOTAL_GB"],
                    _ => &[],
                };
                let regional = Recorded::read(self, Some(self.region()?)).await?;
                Ok(pools.iter().map(|metric| regional.quota(metric, PROVIDER.gibibytes(disk.bytes).ok())).collect())
            }
            Order::Snapshot => Ok(vec![Recorded::read(self, None).await?.quota("SNAPSHOTS", Some(1))]),
            Order::Address(_) => Ok(vec![Recorded::read(self, Some(self.region()?)).await?.quota("STATIC_ADDRESSES", Some(1))]),
        }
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
            let held = row.specific_reservation?;
            let configuration = held.instance_properties?;
            let applicable = row.status == Some(reservation::Status::Ready)
                && row.specific_reservation_required != Some(true)
                && configuration.machine_type.as_deref() == Some(name)
                && card_counts(configuration.guest_accelerators.iter().map(|unit| (unit.accelerator_type.as_deref(), unit.accelerator_count))) == expected
                && configuration.local_ssds.len() == disks
                && configuration.min_cpu_platform.is_none()
                && row.resource_policies.is_empty()
                && matches!(row.confidential_compute_type, None | Some(reservation::ConfidentialComputeType::Unspecified));
            let available = u32::try_from(held.assured_count?.saturating_sub(held.in_use_count?)).unwrap_or_default();
            applicable.then_some(Reservation { id: row.name?, account: self.id.clone(), zone: zone.to_owned(), available, observed })
        });
        Ok(open.collect())
    }
}

async fn machine_quotas(project: &Project, name: &str, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (zone, region) = (zone_of(project, project.location())?, project.region()?);
    let measured = async {
        let machine = machine_type(project, zone, name).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
        let demand = demand(&machine);
        let gigabytes = bundled_gibibytes(&machine);
        let disks = (machine.accelerators.is_empty() && gigabytes != Some(0)).then(|| ("local_ssd_total_storage_per_vm_family", series(name), gigabytes));
        let families = demand.family.map(|metric| (metric, demand.name.clone(), demand.count)).into_iter().chain(disks);
        let read = future::join_all(families.map(|family| family_quotas(project, [region, zone], family, at))).await;
        Ok::<_, ProviderError>((demand, read.into_iter().flat_map(|quotas| quotas.unwrap_or_else(|error| vec![Err(error)])).collect::<Vec<_>>()))
    };
    let (everywhere, regional, measured) = future::join3(Recorded::read(project, None), Recorded::read(project, Some(region)), measured).await;
    let (demand, measured) = measured?;
    let reserved = |quota: Quota| Quota { counts_reservations: true, ..quota };
    let shared = everywhere.map(|held| held.find(demand.everywhere, demand.count)).transpose().map(|quota| quota.flatten().map(reserved));
    let regional = match regional {
        Err(error) => vec![Err(error)],
        Ok(held) => {
            let pool = demand.family.is_none().then(|| held.quota(&demand.name, demand.count).map(reserved));
            held.find("INSTANCES", Some(1)).into_iter().chain(pool).collect()
        }
    };
    Ok(shared.into_iter().chain(regional).chain(measured).collect())
}

fn series(name: &str) -> String { name.split('-').next().unwrap_or_default().to_ascii_uppercase() }

fn demand(machine: &MachineType) -> Demand {
    let size = machine.name.as_deref().unwrap_or_default();
    let words = size.split('-').collect::<Vec<_>>();
    let series = series(size);
    let card = machine.accelerators.iter().filter_map(|unit| unit.guest_accelerator_type.as_deref()).find(|kind| kind.starts_with("nvidia-"));
    let regional = match (card, words.as_slice()) {
        (_, ["ct4p", ..]) => Some("TPU_PODSLICE_V4".to_owned()),
        (_, ["ct5l", ..]) => Some("TPU_LITE_DEVICE_V5".to_owned()),
        (_, ["ct5lp", ..]) => Some("TPU_LITE_PODSLICE_V5".to_owned()),
        (Some("nvidia-tesla-a100"), _) => Some("NVIDIA_A100_GPUS".to_owned()),
        (Some("nvidia-a100-80gb"), _) => Some("NVIDIA_A100_80GB_GPUS".to_owned()),
        (None, ["n1", "megamem" | "ultramem", ..]) => Some("M1_CPUS".to_owned()),
        (None, ["custom" | "e2" | "f1" | "g1" | "n1", ..]) => Some("CPUS".to_owned()),
        (None, ["c2" | "c2d" | "c3" | "m1" | "m2" | "m3" | "n2" | "n2d" | "t2a" | "t2d", ..]) => Some(format!("{series}_CPUS")),
        _ => None,
    };
    let (everywhere, family, name, count) = match (chips(size), card) {
        (Some(chips), _) => ("GPUS_ALL_REGIONS", "tpus_per_tpu_family", series, Some(chips.into())),
        (None, Some(card)) => {
            let name = card.split('-').filter(|word| !word.ends_with("gb")).join("_").to_ascii_uppercase();
            ("GPUS_ALL_REGIONS", "gpus_per_gpu_family", name, hardware(machine).gpus.map(u64::from))
        }
        (None, None) => ("CPUS_ALL_REGIONS", "cpus_per_vm_family", if series == "M4N" { "M4".to_owned() } else { series }, machine.guest_cpus.and_then(|count| count.try_into().ok())),
    };
    Demand { everywhere, family: regional.is_none().then_some(family), name: regional.unwrap_or(name), count }
}

async fn family_quotas(
    project: &Project,
    [region, zone]: [&str; 2],
    (metric, family, required): (&'static str, String, Option<u64>),
    at: Timestamp,
) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let metrics = project.client.open(MetricService::builder()).await?;
    let label = metric.split_once("_per_").map_or(metric, |(_, label)| label);
    let sampled = |time: Timestamp| google_cloud_wkt::Timestamp::clamp(time.as_second(), time.subsec_nanosecond());
    let read = async |measurement: &str, span: SignedDuration| {
        let filter = format!(
            "project={:?} AND resource.type=\"compute.googleapis.com/Location\" AND resource.labels.location=one_of({region:?},{zone:?}) \
             AND metric.type=\"compute.googleapis.com/quota/{metric}/{measurement}\" AND metric.labels.{label}=one_of({family:?},{:?})",
            project.id,
            family.to_ascii_lowercase()
        );
        let interval = TimeInterval::new().set_start_time(sampled(at - span)).set_end_time(sampled(at));
        let listed = metrics.list_time_series().set_name(format!("projects/{}", project.id)).set_filter(filter).set_interval(interval).set_view(TimeSeriesView::Full).by_item();
        let rows = items(listed).try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "read Compute Engine family quota metrics"))?;
        let counts = rows.into_iter().filter_map(|row| {
            let latest = row.points.into_iter().filter_map(|point| Some((point.interval?.end_time?.seconds(), *point.value?.int64_value()?))).max()?;
            Some((row.metric?.labels.remove("limit_name")?, latest))
        });
        Ok::<_, ProviderError>(counts.into_grouping_map().max())
    };
    let (limits, usage) = future::join(read("limit", SignedDuration::from_mins(20)), read("usage", SignedDuration::from_hours(24))).await;
    let (limits, usage) = (limits?, usage?);
    let missing = || ProviderError::sdk(PROVIDER, "read Compute Engine family quota metrics")(format!("Cloud Monitoring holds no {metric} limit of {family} in {region}"));
    (!limits.is_empty()).ok_or_else(missing)?;
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    let quotas = limits.into_iter().sorted().map(|(name, (_, limit))| {
        let (seconds, used) = usage.get(&name).copied().unwrap_or((at.as_second(), 0));
        let quota = scope.quota(&format!("{metric}/{family}/{name}"), used.try_into().ok(), limit.try_into().ok(), required)?;
        Ok(Quota { observed: Timestamp::from_second(seconds).ok(), counts_reservations: true, ..quota })
    });
    Ok(quotas.collect())
}

fn card_counts<'spec>(cards: impl IntoIterator<Item = (Option<&'spec str>, Option<i32>)>) -> HashMap<Option<&'spec str>, i32> {
    let named = cards.into_iter().map(|(kind, count)| (kind.and_then(|kind| kind.rsplit('/').next()), count.unwrap_or_default()));
    named.filter(|(_, count)| *count > 0).into_grouping_map().sum()
}
