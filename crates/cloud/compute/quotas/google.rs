use core::num::NonZero;
use std::collections::HashMap;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, TryFutureExt, TryStreamExt, future, stream, stream::BoxStream};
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
use zirbana_accounts::google::compute_engine::zone_of;
use zirbana_accounts::google::{Project, applicable_limit, items};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, DiskOrder, MachineOrder, Order, Reservation};
use crate::addresses::AddressFamily;
use crate::hardware::google::{STANDARD_DISK, bundled_gibibytes, chips, hardware, machine_type, series};
use crate::machines::google::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

const METRICS: &str = "compute.googleapis.com/";
const SERVICE: &str = "compute.googleapis.com";

// --- [TYPES] ---------------------------------------------------------------------------

struct Demand {
    everywhere: Option<&'static str>,
    pool: Pool,
    units: Option<u64>,
}

enum Pool {
    Regional(&'static str),
    Titled(&'static str),
    Family { regional: Option<String>, metric: &'static str, name: String },
}

impl Demand {
    fn new(machine: &MachineType) -> Self {
        let size = machine.name.as_deref().unwrap_or_default();
        let series = series(size);
        let card = machine.accelerators.iter().filter_map(|unit| unit.guest_accelerator_type.as_deref()).find(|kind| kind.starts_with("nvidia-"));
        match (chips(size), card) {
            (Some(chips), _) => Self {
                everywhere: None,
                pool: match series.as_str() {
                    "CT4P" => Pool::Regional("TPU_PODSLICE_V4"),
                    "CT5L" => Pool::Regional("TPU_LITE_DEVICE_V5"),
                    "CT5LP" => Pool::Regional("TPU_LITE_PODSLICE_V5"),
                    "CT5P" => Pool::Titled("TPU v5p chips"),
                    _ => Pool::Family { regional: None, metric: "tpus_per_tpu_family", name: series },
                },
                units: Some(chips.into()),
            },
            (None, Some(card)) => {
                let regional = match card {
                    "nvidia-tesla-a100" => Some("NVIDIA_A100_GPUS".to_owned()),
                    "nvidia-a100-80gb" => Some("NVIDIA_A100_80GB_GPUS".to_owned()),
                    _ => None,
                };
                let name = card.split('-').filter(|word| !word.ends_with("gb")).join("_").to_ascii_uppercase();
                Self { everywhere: Some("GPUS_ALL_REGIONS"), pool: Pool::Family { regional, metric: "gpus_per_gpu_family", name }, units: hardware(machine).gpus.map(u64::from) }
            }
            (None, None) => {
                let regional = match series.as_str() {
                    "N1" if ["-megamem-", "-ultramem-"].iter().any(|shape| size.contains(shape)) => "M1_CPUS".to_owned(),
                    "CUSTOM" | "E2" | "F1" | "G1" | "N1" => "CPUS".to_owned(),
                    _ => format!("{series}_CPUS"),
                };
                let name = if series == "M4N" { "M4".to_owned() } else { series };
                let units = machine.guest_cpus.and_then(|count| count.try_into().ok());
                Self { everywhere: Some("CPUS_ALL_REGIONS"), pool: Pool::Family { regional: Some(regional), metric: "cpus_per_vm_family", name }, units }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Performance {
    pub iops: u64,
    pub throughput: u64,
}

impl Performance {
    pub(crate) fn billed(disk: &DiskOrder<'_>) -> Option<Self> {
        let gibibytes = disk.bytes.get().div_ceil(GIB);
        let [iops, throughput] = [disk.kind.and_then(|kind| kind.iops), disk.kind.and_then(|kind| kind.throughput)].map(|rate| rate.map(|rate| NonZero::<u64>::from(rate).get()));
        let above = |most: u64| {
            let [default_iops, default_throughput] = if gibibytes > 6 { [(6 * gibibytes + 3_000).min(most), (3 * gibibytes / 2 + 140).min(2_400)] } else { [500 * gibibytes, 140] };
            Self { iops: iops.unwrap_or(default_iops).saturating_sub(3_000), throughput: throughput.unwrap_or(default_throughput).saturating_sub(140) }
        };
        match disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()) {
            "pd-standard" | "pd-balanced" | "pd-ssd" => Some(Self { iops: 0, throughput: 0 }),
            "pd-extreme" => iops.map(|iops| Self { iops, throughput: 0 }),
            "hyperdisk-balanced" => Some(above(160_000)),
            "hyperdisk-balanced-high-availability" => Some(above(100_000)),
            "hyperdisk-extreme" => Some(Self { iops: iops.unwrap_or((100 * gibibytes).min(350_000)), throughput: 0 }),
            "hyperdisk-ml" => Some(Self { iops: 0, throughput: throughput.unwrap_or((24 * gibibytes).max(400)) }),
            "hyperdisk-throughput" => Some(Self { iops: 0, throughput: throughput.unwrap_or((90 * gibibytes / 1_024).min(2_400)) }),
            _ => None,
        }
    }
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
            let counted = async |region: Option<&str>, metric: &str| Ok::<_, ProviderError>(vec![Usage::read(self, region, at).await?.quota(metric, Some(1))]);
            let quotas = match order {
                Order::Server(machine) => server_quotas(self, machine.size.name(PROVIDER)?, at).await?,
                Order::Disk(disk) => disk_quotas(&Usage::read(self, Some(self.region()?), at).await?, &disk)?,
                Order::Snapshot => counted(None, "SNAPSHOTS").await?,
                Order::Image => counted(None, "IMAGES").await?,
                Order::PublicAddress => counted(Some(self.region()?), "IN_USE_ADDRESSES").await?,
                Order::Address(AddressFamily::Ipv4) => counted(Some(self.region()?), "STATIC_ADDRESSES").await?,
                Order::Address(AddressFamily::Ipv6(_)) => counted(Some(self.region()?), "STATIC_EXTERNAL_IPV6_ADDRESS_RANGES").await?,
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }

    async fn reservations(&self, machine: &MachineOrder<'_>, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (machine.size.name(PROVIDER)?, zone_of(self, self.location())?);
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

// --- [DISKS]

fn disk_quotas(regional: &Usage, disk: &DiskOrder<'_>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str());
    let (capacity, [iops, throughput]): (&[_], [Option<&str>; 2]) = match kind {
        "pd-standard" => (&["DISKS_TOTAL_GB"], [None, None]),
        "pd-balanced" | "pd-ssd" => (&["SSD_TOTAL_GB"], [None, None]),
        "pd-extreme" => (&["SSD_TOTAL_GB"], [Some("PD_EXTREME_TOTAL_PROVISIONED_IOPS"), None]),
        "hyperdisk-balanced" | "hyperdisk-balanced-high-availability" => (&["HDB_TOTAL_GB"], [Some("HDB_TOTAL_IOPS"), Some("HDB_TOTAL_THROUGHPUT")]),
        "hyperdisk-extreme" => (&["HDX_TOTAL_GB", "SSD_TOTAL_GB"], [None, None]),
        "hyperdisk-ml" => (&["HDML_TOTAL_GB"], [None, Some("HDML_TOTAL_THROUGHPUT")]),
        "hyperdisk-throughput" => (&["HDT_TOTAL_GB", "DISKS_TOTAL_GB"], [None, None]),
        _ => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("no quota is known for this kind of disk"))),
    };
    let gibibytes = disk.added_gibibytes().checked_mul(if kind == "hyperdisk-balanced-high-availability" || is_regional(disk) { 2 } else { 1 });
    let billed = Performance::billed(disk);
    let rates = [(iops, billed.map(|billed| billed.iops)), (throughput, billed.map(|billed| billed.throughput))].into_iter().filter(|(_, units)| disk.current.is_none() && *units != Some(0));
    let rates = rates.filter_map(|(metric, units)| metric.map(|metric| regional.quota(metric, units)));
    Ok(capacity.iter().map(|metric| regional.quota(metric, gibibytes)).chain(rates).collect())
}

pub(crate) fn is_regional(disk: &DiskOrder<'_>) -> bool { disk.current.is_some_and(|current| current.id.contains("/regions/")) }

// --- [SERVERS]

async fn server_quotas(project: &Project, name: &str, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (zone, region) = (zone_of(project, project.location())?, project.region()?);
    let machine = machine_type(project, zone, name).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
    let Demand { everywhere, pool, units } = Demand::new(&machine);
    let everywhere = async {
        let Some(metric) = everywhere else { return Ok(None) };
        Usage::read(project, None, at).await.and_then(|usage| usage.find(metric, units).transpose())
    };
    let regional = async {
        match Usage::read(project, Some(region), at).await {
            Err(error) => (Some(Err(error)), Vec::new()),
            Ok(usage) => (usage.find("INSTANCES", Some(1)), pool_quotas(project, &usage, [region, zone], pool, units).await.unwrap_or_else(|error| vec![Err(error)])),
        }
    };
    let (series, bundled) = (series(name), machine.accelerators.is_empty().then(|| bundled_gibibytes(&machine)));
    let disks = async {
        match bundled {
            None | Some(Some(0)) => Vec::new(),
            Some(gibibytes) => family_quotas(project, [region, zone], ("local_ssd_total_storage_per_vm_family", &series), gibibytes, at).await.unwrap_or_else(|error| vec![Err(error)]),
        }
    };
    let (everywhere, (instances, pooled), disks) = Box::pin(future::join3(everywhere, regional, disks)).await;
    let reservable = |quota| Quota { counts_reservations: true, ..quota };
    Ok(everywhere.transpose().into_iter().map_ok(reservable).chain(instances).chain(pooled.into_iter().chain(disks).map_ok(reservable)).collect())
}

async fn pool_quotas(project: &Project, regional: &Usage, places: [&str; 2], pool: Pool, units: Option<u64>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    match pool {
        Pool::Regional(metric) => Ok(vec![regional.quota(metric, units)]),
        Pool::Titled(title) => Ok(vec![regional.quota(&titled_metric(project, title).await?, units)]),
        Pool::Family { regional: own, metric, name } => match own.and_then(|own| regional.find(&own, units)) {
            Some(quota) => Ok(vec![quota]),
            None => family_quotas(project, places, (metric, &name), units, regional.observed).await,
        },
    }
}

// --- [FAMILIES]

async fn family_quotas(project: &Project, places: [&str; 2], (metric, name): (&str, &str), units: Option<u64>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (limits, usage) = future::join(project.service_quotas(SERVICE), family_usage(project, places, metric, name, at)).await;
    let (limits, usage) = (limits?, usage?);
    let limits = limits.iter().filter(|quota| quota.metric.strip_prefix(METRICS) == Some(metric)).filter_map(|quota| {
        let limit = applicable_limit(quota, &places, |family| family.eq_ignore_ascii_case(name))?;
        Some((&quota.quota_id, limit.details.as_ref()?.value))
    });
    let limits = limits.collect::<Vec<_>>();
    let [region, _] = places;
    (!limits.is_empty()).ok_or_else(|| ProviderError::sdk(PROVIDER, "read the limit of a machine family")(format!("Cloud Quotas lists no {metric} of {name} in {region}")))?;
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    let limited = limits.into_iter().filter_map(|(id, limit)| Some((id, u64::try_from(limit).ok()?)));
    let quotas = limited.map(|(id, limit)| {
        let (seconds, used) = usage.get(id).copied().unwrap_or((at.as_second(), 0));
        scope.quota(&format!("{metric}/{name}"), used.try_into().ok(), Some(limit), units, Timestamp::from_second(seconds).unwrap_or(at))
    });
    Ok(quotas.collect())
}

async fn titled_metric(project: &Project, title: &str) -> Result<String, ProviderError> {
    let limits = project.service_quotas(SERVICE).await?;
    let quota = limits.iter().find(|quota| [&quota.metric_display_name, &quota.quota_display_name].iter().any(|name| name.starts_with(title)));
    let metric = quota.and_then(|quota| quota.metric.strip_prefix(METRICS)).map(str::to_ascii_uppercase);
    metric.ok_or_else(|| PROVIDER.refuse(title, Refusal::Unsupported("Cloud Quotas lists no quota of this name")))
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
