use core::iter;
use core::num::NonZero;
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
use zirbana_accounts::google::compute_engine::{resource_path, zone_of};
use zirbana_accounts::google::{Project, applicable_limit, items};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Estimate, google::Meters};

use super::{Availability, Catalog, DiskOrder, MachineOrder, Offer, Order, Place, Storage, boot_disk, notes};
use crate::addresses::AddressFamily;
use crate::hardware::google::{STANDARD_DISK, boot_disk_kind, bundled_gibibytes, chips, hardware, machine_type, series, shared_cores, shares_card};
use crate::hardware::{DiskKind, Hardware};
use crate::machines::google::{Launch, PROVIDER};
use crate::quotas::{Limit, Reservation, Usage};

// --- [VALUES] --------------------------------------------------------------------------

const METRICS: &str = "compute.googleapis.com/";
const SERVICE: &str = "compute.googleapis.com";

// --- [TYPES] ---------------------------------------------------------------------------

enum Pool {
    Everywhere(&'static str),
    Machines,
    Region(&'static str),
    Titled(&'static str),
    Family { regional: Option<String>, metric: &'static str, name: String },
}

struct DiskTerms {
    capacity: &'static [&'static str],
    iops: Rate,
    throughput: Rate,
}

struct Rate {
    metric: Option<&'static str>,
    billed: Option<u64>,
}

impl DiskTerms {
    fn of(disk: &DiskOrder<'_>) -> Option<Self> {
        let gibibytes = disk.bytes.get().div_ceil(GIB);
        let [iops, throughput] = [disk.kind.as_ref().and_then(|kind| kind.iops), disk.kind.as_ref().and_then(|kind| kind.throughput)].map(|rate| rate.map(|rate| NonZero::<u64>::from(rate).get()));
        let free = || Rate { metric: None, billed: Some(0) };
        let counted = |metric, billed| Rate { metric: Some(metric), billed };
        let balanced = |most: u64| {
            let [default_iops, default_throughput] = if gibibytes > 6 { [(6 * gibibytes + 3_000).min(most), (3 * gibibytes / 2 + 140).min(2_400)] } else { [500 * gibibytes, 140] };
            Self {
                capacity: &["HDB_TOTAL_GB"],
                iops: counted("HDB_TOTAL_IOPS", Some(iops.unwrap_or(default_iops).saturating_sub(3_000))),
                throughput: counted("HDB_TOTAL_THROUGHPUT", Some(throughput.unwrap_or(default_throughput).saturating_sub(140))),
            }
        };
        Some(match disk.kind_or(STANDARD_DISK) {
            "pd-standard" => Self { capacity: &["DISKS_TOTAL_GB"], iops: free(), throughput: free() },
            "pd-balanced" | "pd-ssd" => Self { capacity: &["SSD_TOTAL_GB"], iops: free(), throughput: free() },
            "pd-extreme" => Self { capacity: &["SSD_TOTAL_GB"], iops: counted("PD_EXTREME_TOTAL_PROVISIONED_IOPS", iops), throughput: free() },
            "hyperdisk-balanced" => balanced(160_000),
            "hyperdisk-balanced-high-availability" => balanced(100_000),
            "hyperdisk-extreme" => Self { capacity: &["HDX_TOTAL_GB", "SSD_TOTAL_GB"], iops: Rate { metric: None, billed: iops.or_else(|| Some((100 * gibibytes).min(350_000))) }, throughput: free() },
            "hyperdisk-ml" => Self { capacity: &["HDML_TOTAL_GB"], iops: free(), throughput: counted("HDML_TOTAL_THROUGHPUT", throughput.or_else(|| Some((24 * gibibytes).max(400)))) },
            "hyperdisk-throughput" =>
                Self { capacity: &["HDT_TOTAL_GB", "DISKS_TOTAL_GB"], iops: free(), throughput: Rate { metric: None, billed: throughput.or_else(|| Some((90 * gibibytes / 1_024).min(2_400))) } },
            _ => return None,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (zone, region, name) = (zone_of(self, self.location())?, self.region()?, machine.map(|machine| machine.size.name(PROVIDER)).transpose()?);
        let machines = async {
            match name {
                None => items(self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone).by_item()).try_collect().await,
                Some(name) => machine_type(self, zone, name).await.map(Vec::from_iter),
            }
        };
        let status = async {
            let zone = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            zone.map(|zone| zone.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let image = machine.and_then(MachineOrder::launch::<Launch>).map(|launch| boot_image(self, &launch.image));
        let (machines, status, meters, image) = Box::pin(future::join4(machines, status, meters(self, at), OptionFuture::from(image))).await;
        let licenses = image.iter().flatten().flat_map(|image| &image.licenses).filter_map(|license| license.rsplit('/').next()).join(", ");
        let fee = (!licenses.is_empty()).then(|| format!("the fee of its image's licenses ({licenses}), if Google Cloud bills one, comes on top"));
        let machines: Vec<MachineType> = machines?;
        let offers = machines.into_iter().map(|machine| {
            let name = machine.name.clone().unwrap_or_default();
            let unlisted = machine.self_link.is_none().then(|| format!("the zone answers no machine type {name}, so its shape and availability are unconfirmed"));
            let availability = match (machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()), status.as_ref()) {
                (Some(State::Obsolete | State::Deleted), _) | (_, Ok(Some(Status::Down))) => Availability::Unavailable,
                (None | Some(State::Active | State::Deprecated), Ok(Some(Status::Up))) if unlisted.is_none() => Availability::Offered,
                _ => Availability::Unknown,
            };
            let hardware = hardware(&machine);
            let limit = machine.maximum_persistent_disks_size_gb.and_then(|maximum| u64::try_from(maximum).ok()?.checked_mul(GIB));
            let estimate = meters.as_ref().map_or_else(Estimate::unknown, |meters| hourly(meters, &machine, &hardware));
            let shared = (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned());
            Offer {
                provider: PROVIDER,
                name,
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Place { location: Location { region: Some(region.to_owned()), zone: Some(zone.to_owned()) }, availability, .. }].into(),
                estimate,
                notes: notes([status.as_ref().err()]).into_iter().chain(unlisted).chain(shared).chain(fee.clone()).collect(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder<'_>) -> Vec<Result<Order<'static>, ProviderError>> {
        let (boot, launch) = (machine.boot, machine.launch::<Launch>());
        let disk = async {
            let bytes = match (boot.bytes, launch) {
                (None, Some(launch)) => boot_image(self, &launch.image).await?.disk_size_gb.and_then(|gibibytes| NonZero::new(u64::try_from(gibibytes).ok()?.checked_mul(GIB)?)),
                (bytes, _) => bytes,
            };
            let kind = boot.kind.cloned().map_or_else(|| Ok(DiskKind { name: boot_disk_kind(machine.size.name(PROVIDER)?).to_owned(), .. }), Ok::<_, ProviderError>)?;
            boot_disk(PROVIDER, bytes, Some(kind))
        };
        iter::once(disk.await).chain(launch.filter(|launch| launch.external_ip).map(|_| Ok(Order::PublicAddress))).collect()
    }

    async fn estimate(&self, order: &Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        const PLACED: &str = "Google Cloud keeps it in the multi-region nearest to the disk, which costs more, unless the snapshot settings of the project name a region";
        match order {
            Order::Server(machine) => self.offer(machine, at).await.map(|offer| offer.estimate),
            Order::Disk(disk) => meters(self, at).await.map(|meters| disk_price(&meters, disk)),
            Order::Snapshot => metered(self, "Storage PD Snapshot", at).await.map(|stored| stored.omit([PLACED.to_owned()])),
            Order::Image => metered(self, "Storage Image", at).await,
            Order::Address(AddressFamily::Ipv6(_)) => Ok(Estimate::free(&order.to_string())),
            Order::PublicAddress => metered(self, "External IP Charge on a Standard VM", at).await,
            Order::Address(AddressFamily::Ipv4) => metered(self, "Static Ip Charge", at).await,
        }
    }

    async fn quotas(&self, order: &Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (region, metric) = match order {
            Order::Server(machine) => return server_quotas(self, machine.size.name(PROVIDER)?, at).await,
            Order::Disk(disk) => return disk_quotas(&usage(self, Some(self.region()?), at).await?, disk),
            Order::Snapshot => (None, "SNAPSHOTS"),
            Order::Image => (None, "IMAGES"),
            Order::PublicAddress => (Some(self.region()?), "IN_USE_ADDRESSES"),
            Order::Address(AddressFamily::Ipv4) => (Some(self.region()?), "STATIC_ADDRESSES"),
            Order::Address(AddressFamily::Ipv6(_)) => (Some(self.region()?), "STATIC_EXTERNAL_IPV6_ADDRESS_RANGES"),
        };
        Ok(vec![usage(self, region, at).await?.quota(metric, Some(1))])
    }

    async fn reservations(&self, machine: &MachineOrder<'_>, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (machine.size.name(PROVIDER)?, zone_of(self, self.location())?);
        let rows = async {
            let reservations = self.client.open(Reservations::builder()).await?;
            items(reservations.list().set_project(&self.id).set_zone(zone).by_item()).try_collect::<Vec<_>>().await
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

// --- [PRICES]

async fn meters(project: &Project, at: Timestamp) -> Result<Arc<Meters>, ProviderError> { Meters::read(&project.client, "6F81-5844-456A", project.region()?, at).await }

async fn metered(project: &Project, meter: &str, at: Timestamp) -> Result<Estimate, ProviderError> { meters(project, at).await.map(|meters| meters.estimate(meter)) }

fn disk_price(meters: &Meters, disk: &DiskOrder<'_>) -> Estimate {
    let kind = disk.kind_or(STANDARD_DISK);
    let family = match kind.strip_prefix("pd-") {
        Some("standard") => "Storage PD".to_owned(),
        Some("ssd") => "SSD backed PD".to_owned(),
        Some(family) => format!("{family} PD"),
        None => kind.to_owned(),
    };
    let family = if is_regional(disk) { format!("Regional {family}") } else { family };
    let capacity = meters.estimate(&format!("{family} Capacity")).of_bytes(disk.bytes);
    match DiskTerms::of(disk).and_then(|terms| Some([("IOPS", terms.iops.billed?), ("Throughput", terms.throughput.billed?)])) {
        None => capacity.omit([format!("{kind} is billed for its performance too, and the order states none that is known")]),
        Some(billed) => {
            let billed = billed.into_iter().filter(|(_, units)| *units > 0);
            iter::once(capacity).chain(billed.map(|(rate, units)| meters.estimate(&format!("{family} {rate}")).times(units.into()))).sum()
        }
    }
}

fn hourly(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Estimate {
    let name = machine.name.as_deref().unwrap_or_default();
    let unknown = || Gap::Omitted(format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part")).into();
    parts(meters, machine, hardware).map_or_else(unknown, |parts| meters.hourly(name, &parts))
}

fn parts(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(String, Decimal)>> {
    let name = machine.name.as_deref()?;
    let words = name.split('-').collect::<Vec<_>>();
    let vcpus = Decimal::from(hardware.vcpus?);
    let whole = match (words.as_slice(), chips(name)) {
        (["f1", ..], _) => Some(("Micro Instance with burstable CPU".to_owned(), Decimal::ONE)),
        (["g1", ..], _) => Some(("Small Instance with 1 VCPU".to_owned(), Decimal::ONE)),
        (["ct5l" | "ct5lp", ..], Some(chips)) => Some(("TpuV5e".to_owned(), chips.into())),
        ([series, ..], Some(chips)) => Some((series.replacen("ct", "TpuV", 1), chips.into())),
        _ => None,
    };
    if let Some(part) = whole {
        return Some(vec![part]);
    }
    if shares_card(machine) {
        let disk = Decimal::from(bundled_gibibytes(machine)?) * Decimal::from(GIB);
        let parts = [("1/8 vGPU no lssd".to_owned(), vcpus / Decimal::from(6)), ("vGPU G4 Instance Local SSD".to_owned(), disk)];
        return Some(parts.into_iter().filter(|(_, quantity)| !quantity.is_zero()).collect());
    }
    let family = family(meters, &words)?;
    let memory = Decimal::from(hardware.memory_bytes?);
    let cores = shared_cores(name).or_else(|| (machine.is_shared_cpu != Some(true)).then_some(vcpus))?;
    let ceiling = if family == "custom" { Decimal::new(65, 1) } else { Decimal::from(8) } * cores * Decimal::from(GIB);
    let included = if words.ends_with(&["ext"]) { memory.min(ceiling) } else { memory };
    let premium = words.starts_with(&["m2"]).then(|| format!("Memory Optimized Upgrade Premium for {family}"));
    let rated = iter::once(family.to_owned()).chain(premium).flat_map(|group| [(format!("{group} Core"), cores), (format!("{group} Ram"), included)]);
    let disk = match words.as_slice() {
        ["a2" | "a3" | "c3" | "c3d", ..] => "SSD backed Local Storage".to_owned(),
        _ => format!("{family} Local SSD"),
    };
    let disk = (disk, Decimal::from(bundled_gibibytes(machine)?) * Decimal::from(GIB));
    let used = rated.chain([(format!("{family} Extended Ram"), memory - included), disk]).filter(|(_, quantity)| !quantity.is_zero());
    let cards = machine.accelerators.iter().map(|unit| {
        let subject = match unit.guest_accelerator_type.as_deref()? {
            "nvidia-h100-mega-80gb" => "H100 80GB Mega",
            "nvidia-rtx-pro-6000" => "RTX 6000 96GB",
            kind => kind,
        };
        Some((subject.to_owned(), Decimal::from(unit.guest_accelerator_count?)))
    });
    used.map(Some).chain(cards).collect()
}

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
            meters.subjects().filter_map(|subject| subject.strip_suffix("core")).filter(|family| is_spelled(family)).max_by_key(|family| family.len())
        }
        [] => None,
    }
}

// --- [IMAGES]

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

// --- [LIMITS]

fn disk_quotas(regional: &Usage, disk: &DiskOrder<'_>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let kind = disk.kind_or(STANDARD_DISK);
    let DiskTerms { capacity, iops, throughput } = DiskTerms::of(disk).ok_or_else(|| PROVIDER.refuse(kind, Refusal::Unsupported("no quota is known for this kind of disk")))?;
    let gibibytes = disk.added_gibibytes().checked_mul(if kind == "hyperdisk-balanced-high-availability" || is_regional(disk) { 2 } else { 1 });
    let rates = [iops, throughput].into_iter().filter(|rate| disk.current.is_none() && rate.billed != Some(0)).filter_map(|Rate { metric, billed }| Some((metric?, billed)));
    Ok(capacity.iter().map(|metric| (*metric, gibibytes)).chain(rates).map(|(metric, required)| regional.quota(metric, required)).collect())
}

fn is_regional(disk: &DiskOrder<'_>) -> bool { disk.current.is_some_and(|current| current.id.contains("/regions/")) }

async fn usage(project: &Project, region: Option<&str>, observed: Timestamp) -> Result<Usage, ProviderError> {
    let rows = match region {
        None => project.client.open(Projects::builder()).await?.get().set_project(&project.id).send().await.map(|project| project.quotas),
        Some(region) => project.client.open(Regions::builder()).await?.get().set_project(&project.id).set_region(region).send().await.map(|region| region.quotas),
    };
    let limits = rows.map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine quotas"))?.into_iter().filter_map(|row| {
        let name = row.metric.as_ref().and_then(Metric::name)?.to_owned();
        Some(Limit { name, used: row.usage.and_then(|usage| usage.ceil().to_u64()), most: row.limit.and_then(|limit| limit.to_u64()) })
    });
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: region.map(str::to_owned) };
    Ok(Usage { scope, limits: limits.collect(), observed })
}

// --- [SERVERS]

async fn server_quotas(project: &Project, name: &str, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (zone, region) = (zone_of(project, project.location())?, project.region()?);
    let machine = machine_type(project, zone, name).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
    let (regional, unread) = usage(project, Some(region), at).await.map_or_else(|error| (None, Some(Err(error))), |usage| (Some(usage), None));
    let counted = |metric: &str, units| regional.iter().map(|usage| usage.quota(metric, units)).collect();
    let pooled = demands(&machine).into_iter().map(async |(pool, units)| {
        let quotas = match pool {
            Pool::Everywhere(metric) => usage(project, None, at).await.map(|usage| usage.find(metric, units).into_iter().collect()),
            Pool::Machines => return regional.iter().filter_map(|usage| usage.find("INSTANCES", units)).collect::<Vec<_>>(),
            Pool::Region(metric) => Ok(counted(metric, units)),
            Pool::Titled(title) => titled_metric(project, title).await.map(|metric| counted(&metric, units)),
            Pool::Family { regional: own, metric, name } => match own.zip(regional.as_ref()).and_then(|(own, usage)| usage.find(&own, units)) {
                Some(quota) => Ok(vec![quota]),
                None => family_quotas(project, [region, zone], (metric, &name), units, at).await,
            },
        };
        quotas.unwrap_or_else(|error| vec![Err(error)]).into_iter().map_ok(|quota| Quota { counts_reservations: true, ..quota }).collect()
    });
    Ok(future::join_all(pooled).await.into_iter().flatten().chain(unread).collect())
}

fn demands(machine: &MachineType) -> Vec<(Pool, Option<u64>)> {
    let size = machine.name.as_deref().unwrap_or_default();
    let series = series(size);
    let card = machine.accelerators.iter().filter_map(|unit| unit.guest_accelerator_type.as_deref()).find(|kind| kind.starts_with("nvidia-"));
    let family = |regional, metric, name| Pool::Family { regional, metric, name };
    let disks =
        machine.accelerators.is_empty().then(|| (family(None, "local_ssd_total_storage_per_vm_family", series.clone()), bundled_gibibytes(machine))).filter(|(_, gibibytes)| *gibibytes != Some(0));
    let used = match (chips(size), card) {
        (Some(chips), _) => {
            let pool = match series.as_str() {
                "CT4P" => Pool::Region("TPU_PODSLICE_V4"),
                "CT5L" => Pool::Region("TPU_LITE_DEVICE_V5"),
                "CT5LP" => Pool::Region("TPU_LITE_PODSLICE_V5"),
                "CT5P" => Pool::Titled("TPU v5p chips"),
                _ => family(None, "tpus_per_tpu_family", series),
            };
            vec![(Pool::Machines, Some(1)), (pool, Some(chips.into()))]
        }
        (None, Some(card)) => {
            let regional = match card {
                "nvidia-tesla-a100" => Some("NVIDIA_A100_GPUS".to_owned()),
                "nvidia-a100-80gb" => Some("NVIDIA_A100_80GB_GPUS".to_owned()),
                _ => None,
            };
            let name = card.split('-').filter(|word| !word.ends_with("gb")).join("_").to_ascii_uppercase();
            let units = hardware(machine).gpus.map(u64::from);
            vec![(Pool::Everywhere("GPUS_ALL_REGIONS"), units), (Pool::Machines, Some(1)), (family(regional, "gpus_per_gpu_family", name), units)]
        }
        (None, None) => {
            let regional = match series.as_str() {
                "N1" if ["-megamem-", "-ultramem-"].iter().any(|shape| size.contains(shape)) => "M1_CPUS".to_owned(),
                "CUSTOM" | "E2" | "F1" | "G1" | "N1" => "CPUS".to_owned(),
                _ => format!("{series}_CPUS"),
            };
            let name = if series == "M4N" { "M4".to_owned() } else { series };
            let units = machine.guest_cpus.and_then(|count| count.try_into().ok());
            vec![(Pool::Everywhere("CPUS_ALL_REGIONS"), units), (Pool::Machines, Some(1)), (family(Some(regional), "cpus_per_vm_family", name), units)]
        }
    };
    used.into_iter().chain(disks).collect()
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
    let rows = items(request).try_collect::<Vec<_>>().await?;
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
