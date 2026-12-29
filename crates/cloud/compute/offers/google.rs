use core::iter;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{TryStreamExt, future};
use google_cloud_compute_v1::client::{MachineTypes, Zones};
use google_cloud_compute_v1::model::MachineType;
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::machine_type::Architecture;
use google_cloud_compute_v1::model::zone::Status;
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Estimate, google::Meters};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage, beside_capacity, boot_order, notes};
use crate::addresses::AddressFamily;
use crate::disks::DiskKind;
use crate::hardware::{Hardware, architecture};
use crate::machines::google::PROVIDER;
use crate::machines::{BootDisk, Size};
use crate::quotas::Order;

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";

pub(crate) const STANDARD_DISK: &str = "pd-standard";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (zone, region, name) = (zone_of(self, self.location())?, self.region()?, size.map(|size| size.name(PROVIDER)).transpose()?);
        let machines = async {
            match name {
                None => {
                    let types = self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone);
                    items(types.by_item()).map_ok(|machine| (machine, None)).try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine machine types"))
                }
                Some(name) => {
                    let unlisted = || format!("the zone answers no machine type {name}, so its shape and availability are unconfirmed");
                    Ok(match predefined(self, zone, name).await? {
                        None => custom(self, zone, name).await?.map(|machine| (machine, Some(unlisted()))),
                        Some(machine) => Some((machine, None)),
                    }
                    .into_iter()
                    .collect())
                }
            }
        };
        let status = async {
            let zone = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            zone.map(|zone| zone.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let (machines, status, meters) = Box::pin(future::join3(machines, status, Meters::read(&self.client, COMPUTE_ENGINE, region, at))).await;
        let machines: Vec<(MachineType, Option<String>)> = machines?;
        let offers = machines.into_iter().map(|(machine, unlisted)| {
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
                name: machine.name.unwrap_or_default(),
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: zone.to_owned(), availability }].into(),
                estimate,
                notes: notes([status.as_ref().err()]).into_iter().chain(unlisted).chain(shared).collect(),
                ..
            }
        });
        Ok(offers.collect())
    }

    fn boot_disk<'order>(&self, boot: BootDisk<'order>) -> Option<Result<Order<'order>, &'static str>> { Some(boot_order(boot)) }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        if let Order::Machine(size) = order {
            return self.offer(size, at).await.map(|offer| offer.estimate);
        }
        let meters = Meters::read(&self.client, COMPUTE_ENGINE, self.region()?, at).await?;
        let estimate = |name: &str| Estimate::of(name, meters.products(name));
        Ok(match order {
            Order::Disk(disk) => {
                let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str());
                let is_rated = kind.starts_with("hyperdisk-") || kind == "pd-extreme" || disk.kind.is_some_and(DiskKind::has_rates);
                let family = match (kind, kind.strip_prefix("pd-")) {
                    ("pd-standard", _) => "Storage PD".to_owned(),
                    ("pd-ssd", _) => "SSD backed PD".to_owned(),
                    (_, Some(family)) => format!("{family} PD"),
                    (family, None) => family.to_owned(),
                };
                estimate(&format!("{family} Capacity")).of_bytes(disk.bytes).warn(beside_capacity(is_rated))
            }
            Order::Snapshot => estimate("Storage PD Snapshot"),
            Order::Image => estimate("Storage Image"),
            Order::Address(AddressFamily::Ipv4) =>
                Estimate::of("an address in use and an idle one", ["External IP Charge on a Standard VM", "Static Ip Charge"].iter().flat_map(|name| meters.products(name))),
            Order::Machine(_) | Order::Address(AddressFamily::Ipv6(_)) => Estimate::default(),
        })
    }
}

fn hourly(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Estimate {
    let name = machine.name.as_deref().unwrap_or_default();
    let unknown = || Estimate::default().warn([format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part")]);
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

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    match predefined(project, zone, name).await? {
        None => custom(project, zone, name).await,
        machine => Ok(machine),
    }
}

async fn predefined(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        optional(types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await, "read the Compute Engine machine type")
    };
    project.client.cache.get(&format!("{}/{zone}/{name}", project.id), read).await
}

async fn custom(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let shape = || {
        let (family, shape) = name.split_once("custom-")?;
        let (cpus, memory) = shape.strip_suffix("-ext").unwrap_or(shape).split_once('-')?;
        let is_shared = shared_cores(name).is_some();
        let machine = MachineType::new().set_name(name).set_guest_cpus(if is_shared { 2 } else { cpus.parse().ok()? }).set_memory_mb(memory.parse::<i32>().ok()?).set_is_shared_cpu(is_shared);
        Some((machine, (family == "g2-").then(|| format!("g2-standard-{cpus}"))))
    };
    match shape() {
        Some((machine, Some(sibling))) => Ok(predefined(project, zone, &sibling).await?.map(|sibling| machine.set_accelerators(sibling.accelerators))),
        shape => Ok(shape.map(|(machine, _)| machine)),
    }
}

fn shared_cores(name: &str) -> Option<Decimal> {
    let kind = name.strip_prefix("e2-")?;
    match kind.strip_prefix("custom-").unwrap_or(kind).split('-').next()? {
        "micro" => Some(Decimal::new(25, 2)),
        "small" => Some(Decimal::new(5, 1)),
        "medium" => Some(Decimal::ONE),
        _ => None,
    }
}

pub(crate) fn hardware(machine: &MachineType) -> Hardware {
    let mut cards = machine.accelerators.iter().filter(|unit| unit.guest_accelerator_type.as_deref().is_none_or(|kind| kind.starts_with("nvidia-")));
    let gpus = cards.try_fold(0_u32, |total, unit| total.checked_add(unit.guest_accelerator_count?.try_into().ok()?));
    Hardware {
        gpus: gpus.filter(|_| !shares_card(machine)),
        architectures: machine.architecture.iter().filter(|arch| **arch != Architecture::Unspecified).filter_map(Architecture::name).map(architecture).collect(),
        ..Hardware::sized(machine.guest_cpus, machine.memory_mb)
    }
}

fn shares_card(machine: &MachineType) -> bool { machine.name.as_deref().is_some_and(|name| name.starts_with("g4-")) && machine.guest_cpus.is_some_and(|cpus| cpus < 48) }

pub(crate) fn chips(name: &str) -> Option<u32> { name.split('-').find_map(|word| word.strip_suffix('t')?.parse().ok()) }

pub(crate) fn bundled_gibibytes(machine: &MachineType) -> Option<u64> {
    let name = machine.name.as_deref()?;
    let size = match (name.split('-').next()?, name.ends_with("-metal")) {
        ("z4m", _) => Some(14_000),
        ("z4d", true) => Some(7_000),
        ("z3", true) => Some(6_000),
        ("z4d", false) => Some(3_500),
        ("a5x", _) => Some(12_000),
        ("a4x", _) | ("c4" | "c4d", true) | ("z3", false) => Some(3_000),
        ("a2" | "a3" | "a4" | "c3" | "c3d" | "c4" | "c4a" | "c4d" | "c4n" | "g4" | "h4d", false) => Some(375),
        _ => None,
    };
    machine.bundled_local_ssds.as_ref().map_or(Some(0), |disks| u64::try_from(disks.partition_count?).ok()?.checked_mul(size?))
}
