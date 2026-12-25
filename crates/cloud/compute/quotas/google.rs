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
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::google::PROVIDER;
use crate::offers::google::{bundled_gibibytes, chips, custom_machine_type, hardware, machine_type};

// --- [TYPES] ---------------------------------------------------------------------------

struct Demand {
    pool: Pool,
    everywhere: Option<&'static str>,
    count: Option<u64>,
}

enum Pool {
    Region(String),
    Family(&'static str, String),
    Withheld(&'static str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Project {
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (name, zone, region) = (size.name(PROVIDER)?, zone_of(self, self.location())?, self.region()?);
        let everywhere = async { self.client.open(Projects::builder()).await?.get().set_project(&self.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read project-wide quotas")) };
        let regional = async { self.client.open(Regions::builder()).await?.get().set_project(&self.id).set_region(region).send().await.map_err(ProviderError::sdk(PROVIDER, "read regional quotas")) };
        let measured = async {
            let machine =
                machine_type(self, zone, name).await?.or_else(|| custom_machine_type(name)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
            let demand = demand(&machine);
            let (family, refused) = match &demand.pool {
                Pool::Region(_) => (None, None),
                Pool::Family(metric, family) => (Some((*metric, family.clone(), demand.count)), None),
                Pool::Withheld(reason) => (None, Some(Err(PROVIDER.refuse(name, Refusal::Unsupported(reason))))),
            };
            let read = future::join_all(family.into_iter().chain(local_disks(&machine)).map(|family| family_quotas(self, [region, zone], family, at))).await;
            let quotas = read.into_iter().flat_map(|quotas| quotas.unwrap_or_else(|error| vec![Err(error)]));
            Ok::<_, ProviderError>((demand, quotas.chain(refused).collect::<Vec<_>>()))
        };
        let (everywhere, regional, measured) = Box::pin(future::join3(everywhere, regional, measured)).await;
        let (demand, measured) = measured?;
        let within = |place: Option<&str>| QuotaScope { account: self.id.clone(), region: place.map(str::to_owned) };
        let shared = demand.everywhere.and_then(|metric| everywhere.map(|project| recorded(&project.quotas, metric, within(None), demand.count)).transpose()).map(Result::flatten);
        let regional = match regional {
            Err(error) => vec![Err(error)],
            Ok(found) => {
                let held = |metric: &str, count| recorded(&found.quotas, metric, within(Some(region)), count);
                let pool = match &demand.pool {
                    Pool::Region(metric) => Some(held(metric, demand.count).unwrap_or_else(|| Err(ProviderError::sdk(PROVIDER, "read regional quotas")(format!("{region} lists no {metric}"))))),
                    Pool::Family(..) | Pool::Withheld(_) => None,
                };
                held("INSTANCES", Some(1)).into_iter().chain(pool).collect()
            }
        };
        Ok(shared.into_iter().chain(regional).chain(measured).collect())
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let rows = async {
            let reservations = self.client.open(Reservations::builder()).await?;
            let rows = items(reservations.list().set_project(&self.id).set_zone(zone).by_item()).try_collect::<Vec<_>>().await;
            rows.map_err(ProviderError::sdk(PROVIDER, "observe available Compute Engine reservation slots"))
        };
        let (machine, rows) = future::join(machine_type(self, zone, name), rows).await;
        let machine = machine?.or_else(|| custom_machine_type(name)).unwrap_or_default();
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

fn demand(machine: &MachineType) -> Demand {
    let name = machine.name.as_deref().unwrap_or_default();
    let words = name.split('-').collect::<Vec<_>>();
    let series = words.first().copied().unwrap_or_default().to_ascii_uppercase();
    match words.as_slice() {
        ["a2" | "a3" | "a4" | "a4x" | "a5x" | "g2" | "g4", ..] => Demand {
            pool: match words.as_slice() {
                ["a2", "ultragpu", ..] => Pool::Region("NVIDIA_A100_80GB_GPUS".to_owned()),
                ["a2", ..] => Pool::Region("NVIDIA_A100_GPUS".to_owned()),
                ["a3", "megagpu", ..] => Pool::Family("gpus_per_gpu_family", "NVIDIA_H100_MEGA".to_owned()),
                ["a3", "highgpu" | "edgegpu", ..] => Pool::Family("gpus_per_gpu_family", "NVIDIA_H100".to_owned()),
                ["g2", ..] => Pool::Family("gpus_per_gpu_family", "NVIDIA_L4".to_owned()),
                ["g4", ..] => Pool::Family("gpus_per_gpu_family", "NVIDIA_RTX_PRO_6000".to_owned()),
                _ => Pool::Withheld("Compute Engine grants no on-demand quota for its GPUs. Use a reservation, Spot or Flex-start"),
            },
            everywhere: Some("GPUS_ALL_REGIONS"),
            count: hardware(machine).gpus.map(u64::from),
        },
        ["ct3" | "ct3p" | "ct4p" | "ct5l" | "ct5lp" | "ct5p" | "ct6e" | "tpu7x", ..] => Demand {
            pool: match words.as_slice() {
                ["ct4p", ..] => Pool::Region("TPU_PODSLICE_V4".to_owned()),
                ["ct5l", ..] => Pool::Region("TPU_LITE_DEVICE_V5".to_owned()),
                ["ct5lp", ..] => Pool::Region("TPU_LITE_PODSLICE_V5".to_owned()),
                ["ct5p", ..] => Pool::Withheld("Google publishes no API name for its quota. The console lists it as TPU v5p chips"),
                ["tpu7x", ..] => Pool::Family("tpus_per_tpu_family", "tpu7x".to_owned()),
                _ => Pool::Family("tpus_per_tpu_family", series),
            },
            everywhere: None,
            count: chips(name).map(u64::from),
        },
        _ => Demand {
            pool: match words.as_slice() {
                ["n1", "megamem" | "ultramem", ..] => Pool::Region("M1_CPUS".to_owned()),
                ["custom" | "e2" | "f1" | "g1" | "n1", ..] => Pool::Region("CPUS".to_owned()),
                ["c2" | "c2d" | "c3" | "m1" | "m2" | "m3" | "n2" | "n2d" | "t2a" | "t2d", ..] => Pool::Region(format!("{series}_CPUS")),
                ["m4n", ..] => Pool::Family("cpus_per_vm_family", "M4".to_owned()),
                _ => Pool::Family("cpus_per_vm_family", series),
            },
            everywhere: Some("CPUS_ALL_REGIONS"),
            count: machine.guest_cpus.and_then(|count| count.try_into().ok()),
        },
    }
}

fn local_disks(machine: &MachineType) -> Option<(&'static str, String, Option<u64>)> {
    let family = machine.name.as_deref()?.split('-').next().filter(|series| !matches!(*series, "a2" | "a3" | "a4" | "a4x" | "a5x" | "g4"))?;
    let gigabytes = bundled_gibibytes(machine);
    (gigabytes != Some(0)).then(|| ("local_ssd_total_storage_per_vm_family", family.to_ascii_uppercase(), gigabytes))
}

fn recorded(rows: &[model::Quota], name: &str, scope: QuotaScope, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
    let row = rows.iter().find(|row| row.metric.as_ref().and_then(Metric::name) == Some(name))?;
    let (used, limit) = (row.usage.and_then(|usage| usage.ceil().to_u64()), row.limit.and_then(|limit| limit.to_u64()));
    Some(Quota { scope, name: name.to_owned(), used, limit, required, observed: None }.complete(PROVIDER))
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
             AND metric.type=\"compute.googleapis.com/quota/{metric}/{measurement}\" AND metric.labels.{label}={family:?}",
            project.id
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
    let quotas = limits.into_iter().sorted().map(|(name, (_, limit))| {
        let (seconds, used) = usage.get(&name).copied().unwrap_or((at.as_second(), 0));
        let scope = QuotaScope { account: project.id.clone(), region: Some(region.to_owned()) };
        let name = format!("{metric}/{family}/{name}");
        Quota { scope, name, used: used.try_into().ok(), limit: limit.try_into().ok(), required, observed: Timestamp::from_second(seconds).ok() }.complete(PROVIDER)
    });
    Ok(quotas.collect())
}

fn card_counts<'spec>(cards: impl IntoIterator<Item = (Option<&'spec str>, Option<i32>)>) -> BTreeMap<Option<&'spec str>, i32> {
    let named = cards.into_iter().map(|(kind, count)| (kind.and_then(|kind| kind.rsplit('/').next()), count.unwrap_or_default()));
    named.filter(|(_, count)| *count > 0).into_grouping_map().sum().into_iter().collect()
}
