use core::{iter, num::NonZero};
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{
    TryStreamExt,
    future::{self, OptionFuture},
};
use google_cloud_compute_v1::client::{Images, MachineTypes, Projects, Regions, Reservations, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::quota::Metric;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{Image, MachineType, reservation};
use google_cloud_monitoring_v3::client::MetricService;
use google_cloud_monitoring_v3::model::TimeInterval;
use google_cloud_monitoring_v3::model::list_time_series_request::TimeSeriesView;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use zirbana_accounts::google::compute_engine::resource_path;
use zirbana_accounts::google::{PROVIDER, Project, applicable_limit, items};
use zirbana_accounts::quotas::{Quota, QuotaScope, Reservation, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Meters, Price, Quantity, google::COMPUTE_ENGINE};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, DiskOrder, Offer, Order, Place, Storage, boot_disk};
use crate::addresses::AddressFamily;
use crate::hardware::google::{STANDARD_DISK, boot_disk_kind, bundled_gibibytes, chips, hardware, machine_type, series, shares_card};
use crate::hardware::{DiskKind, Hardware};
use crate::machines::{MachineOrder, google::Launch};

// --- [VALUES] --------------------------------------------------------------------------

const METRICS: &str = "compute.googleapis.com/";
const SERVICE: &str = "compute.googleapis.com";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, machine: Option<&MachineOrder>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (zone, region, name) = (self.zone()?, self.region()?, machine.map(|machine| machine.size.name(PROVIDER)).transpose()?);
        let machines = async {
            match name {
                None => items(self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone).by_item()).try_collect().await,
                Some(name) => machine_type(self, zone, name).await.map(|machine| vec![machine]),
            }
        };
        let status = async {
            let zone = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            zone.map(|zone| zone.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let image = machine.map(|machine| machine.launch::<Launch>(PROVIDER)).transpose()?.flatten().map(|launch| boot_image(self, &launch.image));
        let (machines, status, meters, image) = Box::pin(future::join4(machines, status, Meters::google(&self.client, COMPUTE_ENGINE, region, at), OptionFuture::from(image))).await;
        let licenses = image.iter().flatten().flat_map(|image| &image.licenses).filter_map(|license| license.rsplit('/').next()).join(", ");
        let fee = (!licenses.is_empty()).then(|| format!("the fee of its image's licenses ({licenses}), if Google Cloud bills one, comes on top"));
        let gaps = [status.as_ref().err(), image.as_ref().and_then(|image| image.as_ref().err())].into_iter().flatten().map(Gap::from).collect_vec();
        let machines: Vec<MachineType> = machines?;
        let offers = machines.into_iter().map(|machine| {
            let availability = match (machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()), status.as_ref()) {
                (Some(State::Obsolete | State::Deleted), _) | (_, Ok(Some(Status::Down))) => Availability::Unavailable,
                (None | Some(State::Active | State::Deprecated), Ok(Some(Status::Up))) => Availability::Offered,
                _ => Availability::Unknown,
            };
            let hardware = hardware(&machine);
            let limit = machine.maximum_persistent_disks_size_gb.and_then(|maximum| u64::try_from(maximum).ok()?.checked_mul(GIB));
            let estimate = meters.as_ref().map(|meters| price(meters, &machine, &hardware)).into();
            let shared = (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned());
            Offer {
                provider: PROVIDER,
                name: machine.name.unwrap_or_default(),
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Place { location: Location { region: Some(region.to_owned()), zone: Some(zone.to_owned()) }, availability, .. }].into(),
                estimate,
                notes: shared.into_iter().chain(fee.clone()).collect(),
                gaps: gaps.clone(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder) -> Vec<Result<Order<'static>, ProviderError>> {
        let disk = async {
            let bytes = match (machine.boot.bytes, machine.launch::<Launch>(PROVIDER)?) {
                (None, Some(launch)) => boot_image(self, &launch.image).await?.disk_size_gb.and_then(|gibibytes| NonZero::new(u64::try_from(gibibytes).ok()?.checked_mul(GIB)?)),
                (bytes, _) => bytes,
            };
            let kind = machine.boot.kind.clone().map_or_else(|| Ok(DiskKind { name: boot_disk_kind(machine.size.name(PROVIDER)?).to_owned(), .. }), Ok::<_, ProviderError>)?;
            boot_disk(PROVIDER, bytes, Some(kind))
        };
        let address = machine.launch::<Launch>(PROVIDER).ok().flatten().filter(|launch| launch.external_ip).map(|_| Ok(Order::PublicAddress));
        iter::once(disk.await).chain(address).collect()
    }

    async fn quotas(&self, machine: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let (zone, region) = (self.zone()?, self.region()?);
        let machine = machine_type(self, zone, machine.size.name(PROVIDER)?).await?;
        let size = machine.name.as_deref().unwrap_or_default();
        let series = series(size);
        let regional = usage(self, Some(region), at).await;
        let places = [region, zone];
        let instances = regional.as_ref().map(|usage| usage.find(&Metric::Instances.to_string(), Some(1)));
        let disk = async {
            let units = bundled_gibibytes(&machine);
            if !machine.accelerators.is_empty() || units == Some(0) {
                return Ok(Partial::default());
            }
            family_limits(self, places, ("local_ssd_total_storage_per_vm_family", &series), units, at).await
        };
        let processors = async {
            let gpu = machine.accelerators.iter().filter_map(|unit| unit.guest_accelerator_type.as_deref()).find(|kind| kind.starts_with("nvidia-"));
            let (global, local, metric, family, units) = match (chips(size), gpu) {
                (Some(chips), _) => {
                    let units = Some(chips.into());
                    let metric = match series.as_str() {
                        "CT4P" => Metric::TpuPodsliceV4,
                        "CT5L" => Metric::TpuLiteDeviceV5,
                        "CT5LP" => Metric::TpuLitePodsliceV5,
                        "CT5P" => Metric::from(titled_metric(self, "TPU v5p chips").await?.as_str()),
                        _ => return family_limits(self, places, ("tpus_per_tpu_family", &series), units, at).await,
                    };
                    return Ok(regional.iter().map(|usage| usage.quota(&metric.to_string(), units)).collect());
                }
                (None, Some(card)) => {
                    let local = match card {
                        "nvidia-tesla-a100" => Some(Metric::NvidiaA100Gpus),
                        "nvidia-a100-80gb" => Some(Metric::NvidiaA10080GbGpus),
                        _ => None,
                    };
                    let family = card.split('-').filter(|word| !word.ends_with("gb")).join("_").to_ascii_uppercase();
                    (Metric::GpusAllRegions, local, "gpus_per_gpu_family", family, hardware(&machine).gpus.map(u64::from))
                }
                (None, None) => {
                    let local = match series.as_str() {
                        "N1" if ["-megamem-", "-ultramem-"].iter().any(|shape| size.contains(shape)) => Metric::M1Cpus,
                        "CUSTOM" | "E2" | "F1" | "G1" | "N1" => Metric::Cpus,
                        _ => Metric::from(format!("{series}_CPUS").as_str()),
                    };
                    let family = if series == "M4N" { "M4" } else { series.as_str() };
                    (Metric::CpusAllRegions, Some(local), "cpus_per_vm_family", family.to_owned(), machine.guest_cpus.and_then(|count| count.try_into().ok()))
                }
            };
            let local = async {
                match local.as_ref().and_then(Metric::name).and_then(|name| regional.as_ref().ok()?.find(name, units)) {
                    Some(quota) => quota.map(Partial::from),
                    None => family_limits(self, places, (metric, &family), units, at).await,
                }
            };
            let (global_usage, local) = future::join(usage(self, None, at), local).await;
            let all = global_usage.map(|usage| usage.find(&global.to_string(), units));
            Ok([Partial::<Quota>::from(all), local.into()].into_iter().collect())
        };
        let (processors, disk, reservations) = future::join3(processors, disk, reservations(self, zone, &machine, at)).await;
        let pooled = [processors, disk].into_iter().collect::<Partial<Quota>>().reserved(reservations);
        Ok([instances.into(), pooled].into_iter().collect())
    }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        const PLACED: &str = "Google Cloud keeps it in the multi-region nearest to the disk, which costs more, unless the snapshot settings of the project name a region";
        let region = self.region()?;
        let (meter, scope, metric) = match order {
            Order::Disk(disk) => return Ok(disk_quote(self, disk, region, at)),
            Order::Snapshot => (Some(("Storage PD Snapshot", Quantity::Metered, Some(PLACED))), None, Metric::Snapshots),
            Order::Image => (Some(("Storage Image", Quantity::Metered, None)), None, Metric::Images),
            Order::PublicAddress => (Some(("External IP Charge on a Standard VM", Quantity::ONE, None)), Some(region), Metric::InUseAddresses),
            Order::Address(AddressFamily::Ipv4) => (Some(("Static Ip Charge", Quantity::ONE, None)), Some(region), Metric::StaticAddresses),
            Order::Address(AddressFamily::Ipv6(_)) => (None, Some(region), Metric::StaticExternalIpv6AddressRanges),
        };
        let estimate = async move {
            let Some((name, quantity, note)) = meter else { return Ok::<_, ProviderError>(Price::free(order).into()) };
            Ok(Meters::google(&self.client, COMPUTE_ENGINE, region, at).await?.estimate(name, quantity).omit(note.map(str::to_owned)))
        };
        Ok(Quote::new(estimate, async move { usage(self, scope, at).await?.quota(&metric.to_string(), Some(1)) }))
    }
}

async fn boot_image(project: &Project, image: &str) -> Result<Image, ProviderError> {
    let path = resource_path(image);
    let (owner, name) = path.strip_prefix("projects/").and_then(|path| path.split_once('/')).unwrap_or((project.id.as_str(), path));
    let name = name.strip_prefix("global/images/").unwrap_or(name);
    let read = async || {
        let images = project.client.open(Images::builder()).await?;
        let image = match name.strip_prefix("family/") {
            Some(family) => images.get_from_family().set_project(owner).set_family(family).send().await,
            None => images.get().set_project(owner).set_image(name).send().await,
        };
        image.map_err(ProviderError::sdk(PROVIDER, "read the image of the boot disk"))
    };
    project.client.cache.get(&format!("{owner}/{name}"), read).await
}

// --- [PRICES]

fn disk_quote<'order>(project: &'order Project, disk: &'order DiskOrder<'_>, region: &'order str, at: Timestamp) -> Quote<'order> {
    let (kind, gibibytes, [iops, throughput]) = (disk.kind_or(STANDARD_DISK), disk.bytes.get().div_ceil(GIB), disk.rates());
    let balanced = |most: u64| {
        let [default_iops, default_throughput] = if gibibytes > 6 { [(6 * gibibytes + 3_000).min(most), (3 * gibibytes / 2 + 140).min(2_400)] } else { [500 * gibibytes, 140] };
        let beyond_free = ("IOPS", Some(Metric::HdbTotalIops), Some(iops.unwrap_or(default_iops).saturating_sub(3_000)));
        vec![beyond_free, ("Throughput", Some(Metric::HdbTotalThroughput), Some(throughput.unwrap_or(default_throughput).saturating_sub(140)))]
    };
    let (capacity, rates) = match kind {
        "pd-standard" => (vec![Metric::DisksTotalGb], Vec::new()),
        "pd-balanced" | "pd-ssd" => (vec![Metric::SsdTotalGb], Vec::new()),
        "pd-extreme" => (vec![Metric::SsdTotalGb], vec![("IOPS", Some(Metric::PdExtremeTotalProvisionedIops), iops)]),
        "hyperdisk-balanced" => (vec![Metric::HdbTotalGb], balanced(160_000)),
        "hyperdisk-balanced-high-availability" => (vec![Metric::HdbTotalGb], balanced(100_000)),
        "hyperdisk-extreme" => (vec![Metric::from("HDX_TOTAL_GB"), Metric::SsdTotalGb], vec![("IOPS", None, iops.or(Some((100 * gibibytes).min(350_000))))]),
        "hyperdisk-ml" => (vec![Metric::from("HDML_TOTAL_GB")], vec![("Throughput", Some(Metric::from("HDML_TOTAL_THROUGHPUT")), throughput.or(Some((24 * gibibytes).max(400))))]),
        "hyperdisk-throughput" => (vec![Metric::from("HDT_TOTAL_GB"), Metric::DisksTotalGb], vec![("Throughput", None, throughput.or(Some((90 * gibibytes / 1_024).min(2_400))))]),
        _ => (Vec::new(), Vec::new()),
    };
    let regional = disk.current.is_some_and(|current| current.id.contains("/regions/"));
    let copies = if regional || kind == "hyperdisk-balanced-high-availability" { 2 } else { 1 };
    let added = disk.added_gibibytes().checked_mul(copies);
    let unsupported = capacity.is_empty();
    let rates = rates.into_iter().filter(|(.., units)| *units != Some(0));
    let counts = rates.clone().filter_map(move |(_, metric, units)| disk.current.is_none().then_some((metric?, units)));
    let limits = async move {
        (!unsupported).ok_or_else(|| PROVIDER.refuse(kind, Refusal::Unsupported("no quota is known for this kind of disk")))?;
        let limits = usage(project, Some(region), at).await?;
        let metrics = capacity.into_iter().map(|metric| (metric, added)).chain(counts);
        Ok::<Partial<Quota>, ProviderError>(metrics.map(|(metric, units)| limits.quota(&metric.to_string(), units)).collect())
    };
    let estimate = async move {
        let meters = Meters::google(&project.client, COMPUTE_ENGINE, region, at).await?;
        let family = match kind.strip_prefix("pd-") {
            Some("standard") => "Storage PD".to_owned(),
            Some("ssd") => "SSD backed PD".to_owned(),
            Some(family) => format!("{family} PD"),
            None => kind.to_owned(),
        };
        let family = if regional { format!("Regional {family}") } else { family };
        let stored = meters.estimate(&format!("{family} Capacity"), Quantity::capacity(disk.bytes));
        let unstated = unsupported.then(|| format!("{kind} is billed for its performance too, and the order states none that is known"));
        let prices = rates.map(|(name, _, units)| meters.estimate(&format!("{family} {name}"), units.map(|units| Quantity::Pieces(units.into()))));
        Ok::<Partial<Price>, ProviderError>(iter::once(stored.omit(unstated)).chain(prices).collect())
    };
    Quote::new(estimate, limits)
}

fn price(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Partial<Price> {
    let name = machine.name.as_deref().unwrap_or_default();
    let unknown = || Gap::Omitted(format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part")).into();
    parts(meters, machine, hardware).map_or_else(unknown, |parts| meters.total(name, &parts))
}

fn parts(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(String, Quantity)>> {
    let name = machine.name.as_deref()?;
    let words = name.split('-').collect::<Vec<_>>();
    let parts = match (words.as_slice(), chips(name)) {
        (["f1", ..], _) => vec![("Micro Instance with burstable CPU".to_owned(), Quantity::ONE)],
        (["g1", ..], _) => vec![("Small Instance with 1 VCPU".to_owned(), Quantity::ONE)],
        (["ct5l" | "ct5lp", ..], Some(chips)) => vec![("TpuV5e".to_owned(), Quantity::Pieces(chips.into()))],
        ([series, ..], Some(chips)) => vec![(series.replacen("ct", "TpuV", 1), Quantity::Pieces(chips.into()))],
        _ if shares_card(machine) => {
            let share = Decimal::from(hardware.vcpus?) / Decimal::from(6);
            vec![("1/8 vGPU no lssd".to_owned(), Quantity::Pieces(share)), ("vGPU G4 Instance Local SSD".to_owned(), Quantity::Bytes(bundled_bytes(machine)?))]
        }
        (words, _) => resources(meters, words, machine, hardware)?,
    };
    Some(parts.into_iter().filter(|(_, quantity)| !matches!(quantity, Quantity::Pieces(units) | Quantity::Bytes(units) if units.is_zero())).collect())
}

fn resources(meters: &Meters, words: &[&str], machine: &MachineType, hardware: &Hardware) -> Option<Vec<(String, Quantity)>> {
    let (family, memory) = (family(meters, words)?, Decimal::from(hardware.memory_bytes?));
    let cores = match words {
        ["e2", "micro", ..] | ["e2", "custom", "micro", ..] => Decimal::new(25, 2),
        ["e2", "small", ..] | ["e2", "custom", "small", ..] => Decimal::new(5, 1),
        ["e2", "medium", ..] | ["e2", "custom", "medium", ..] => Decimal::ONE,
        _ if machine.is_shared_cpu == Some(true) => return None,
        _ => hardware.vcpus?.into(),
    };
    let ceiling = if family == "custom" { Decimal::new(65, 1) } else { Decimal::from(8) } * cores * Decimal::from(GIB);
    let included = if words.ends_with(&["ext"]) { memory.min(ceiling) } else { memory };
    let premium = words.starts_with(&["m2"]).then(|| format!("Memory Optimized Upgrade Premium for {family}"));
    let rated = iter::once(family.to_owned()).chain(premium).flat_map(|group| [(format!("{group} Core"), Quantity::Pieces(cores)), (format!("{group} Ram"), Quantity::Bytes(included))]);
    let disk = match words {
        ["a2" | "a3" | "c3" | "c3d", ..] => "SSD backed Local Storage".to_owned(),
        _ => format!("{family} Local SSD"),
    };
    let cards = machine.accelerators.iter().map(|unit| {
        let subject = match unit.guest_accelerator_type.as_deref()? {
            "nvidia-h100-mega-80gb" => "H100 80GB Mega",
            "nvidia-rtx-pro-6000" => "RTX 6000 96GB",
            kind => kind,
        };
        Some((subject.to_owned(), Quantity::Pieces(unit.guest_accelerator_count?.into())))
    });
    rated.chain([(format!("{family} Extended Ram"), Quantity::Bytes(memory - included)), (disk, Quantity::Bytes(bundled_bytes(machine)?))]).map(Some).chain(cards).collect()
}

fn bundled_bytes(machine: &MachineType) -> Option<Decimal> { Some(Decimal::from(bundled_gibibytes(machine)?) * Decimal::from(GIB)) }

fn family<'meters>(meters: &'meters Meters, words: &[&str]) -> Option<&'meters str> {
    match words {
        ["n1", "custom", ..] => Some("custom"),
        ["n1", "megamem" | "ultramem", ..] | ["m1" | "m2", ..] => Some("Memory-optimized"),
        ["n1", ..] => Some("N1 Predefined"),
        ["c2", ..] => Some("Compute optimized"),
        ["m3", ..] => Some("M3 Memory-optimized"),
        ["a3", "megagpu", ..] => Some("A3Plus"),
        ["a3", "ultragpu", ..] => Some("A3Ultra"),
        ["a3", kind, ..] if *kind != "highgpu" => None,
        [series, shape @ ..] => {
            let is_spelled = |family: &str| family.strip_prefix(*series).is_some_and(|rest| shape.iter().fold(rest, |left, word| left.strip_prefix(*word).unwrap_or(left)).is_empty());
            meters.subjects().filter_map(|subject| subject.strip_suffix("core")).filter(|family| is_spelled(family)).max_by_key(|family| (family.len(), *family))
        }
        [] => None,
    }
}

// --- [LIMITS]

async fn usage(project: &Project, region: Option<&str>, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
    let rows = match region {
        None => project.client.open(Projects::builder()).await?.get().set_project(&project.id).send().await.map(|project| project.quotas),
        Some(region) => project.client.open(Regions::builder()).await?.get().set_project(&project.id).set_region(region).send().await.map(|region| region.quotas),
    };
    let limits = rows.map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine quotas"))?.into_iter().filter_map(|row| {
        let name = row.metric.as_ref().and_then(Metric::name)?.to_owned();
        Some((name, ServiceLimit { value: row.limit.and_then(|limit| limit.to_u64()), used: row.usage.and_then(|usage| usage.ceil().to_u64()) }))
    });
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: region.map(str::to_owned) };
    Ok(ServiceLimits { scope, limits: Arc::new(limits.collect()), observed })
}

async fn family_limits(project: &Project, places: [&str; 2], (metric, name): (&str, &str), units: Option<u64>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let (limits, usage) = future::join(project.service_quotas(SERVICE), family_usage(project, places, metric, name, at)).await;
    let (limits, usage) = (limits?, usage?);
    let matching = limits.iter().filter(|quota| quota.metric.strip_prefix(METRICS) == Some(metric));
    let mut limits = matching.filter_map(|quota| Some((&quota.quota_id, applicable_limit(quota, &places, |family| family.eq_ignore_ascii_case(name))?))).peekable();
    let [region, _] = places;
    limits.peek().ok_or_else(|| ProviderError::sdk(PROVIDER, "read the limit of a machine family")(format!("Cloud Quotas lists no {metric} of {name} in {region}")))?;
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    let limited = limits.filter_map(|(id, limit)| Some((id, u64::try_from(limit).ok()?)));
    let quotas = limited.map(|(id, limit)| {
        let (seconds, used) = usage.get(id).copied().unwrap_or((at.as_second(), 0));
        scope.quota(&format!("{metric}/{name}"), ServiceLimit { value: Some(limit), used: used.try_into().ok() }, units, Timestamp::from_second(seconds).unwrap_or(at))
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
    let rows = items(request).try_collect::<Vec<_>>().await?;
    let counts = rows.into_iter().filter_map(|row| {
        let latest = row.points.into_iter().filter_map(|point| Some((point.interval?.end_time?.seconds(), *point.value?.int64_value()?))).max()?;
        Some((row.metric?.labels.remove("limit_name")?, latest))
    });
    Ok(counts.into_grouping_map().max())
}

async fn reservations(project: &Project, zone: &str, machine: &MachineType, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
    let reservations = project.client.open(Reservations::builder()).await?;
    let rows = items(reservations.list().set_project(&project.id).set_zone(zone).by_item()).try_collect::<Vec<_>>().await?;
    let open = rows.into_iter().filter_map(|row| {
        let slots = row.specific_reservation?;
        let configuration = slots.instance_properties?;
        let applicable = row.status == Some(reservation::Status::Ready)
            && row.specific_reservation_required != Some(true)
            && configuration.machine_type == machine.name
            && (configuration.guest_accelerators.is_empty() || !machine.accelerators.is_empty())
            && (configuration.local_ssds.is_empty() || machine.bundled_local_ssds.is_some())
            && configuration.min_cpu_platform.is_none()
            && row.resource_policies.is_empty()
            && matches!(row.confidential_compute_type, None | Some(reservation::ConfidentialComputeType::Unspecified));
        let available = u32::try_from(slots.assured_count?.saturating_sub(slots.in_use_count?)).unwrap_or_default();
        applicable.then_some(Reservation { id: row.name?, account: project.id.clone(), zone: zone.to_owned(), available, observed })
    });
    Ok(open.collect())
}
