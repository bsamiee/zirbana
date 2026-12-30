use core::iter;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{TryStreamExt, future};
use google_cloud_compute_v1::client::{Images, MachineTypes, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{Image, MachineType};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::google::compute_engine::{resource_path, zone_of};
use zirbana_accounts::google::{Project, items};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Estimate, google::Meters};

use super::{Availability, BootVolume, Catalog, Location, LocationKind, Offer, Storage, boot_volume, listed, notes};
use crate::addresses::AddressFamily;
use crate::hardware::google::{STANDARD_DISK, boot_disk_kind, bundled_gibibytes, chips, custom, hardware, predefined, shared_cores, shares_card};
use crate::hardware::{DiskKind, Hardware};
use crate::machines::Size;
use crate::machines::google::{Launch, PROVIDER};
use crate::quotas::google::{Performance, is_regional};
use crate::quotas::{DiskOrder, MachineOrder, Order};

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
        let (machines, status, meters) = Box::pin(future::join3(machines, status, meters(self, at))).await;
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

    async fn offer(&self, machine: &MachineOrder<'_>, at: Timestamp) -> Result<Offer, ProviderError> {
        let offer = listed(self, machine.size, at);
        let Some(Launch { image, .. }) = machine.launch() else { return offer.await };
        let (offer, image) = future::join(offer, boot_image(self, image)).await;
        let offer = offer?;
        let licenses = image.iter().flat_map(|image| &image.licenses).filter_map(|license| license.rsplit('/').next()).join(", ");
        let fee = (!licenses.is_empty()).then(|| format!("the fee of its image's licenses ({licenses}), if Google Cloud bills one, comes on top"));
        Ok(Offer { notes: offer.notes.into_iter().chain(fee).collect(), ..offer })
    }

    async fn boot_disk(&self, machine: &MachineOrder<'_>) -> Result<Option<BootVolume>, ProviderError> {
        let bytes = match (machine.boot.bytes, machine.launch::<Launch>()) {
            (None, Some(Launch { image, .. })) => boot_image(self, image).await?.disk_size_gb.and_then(|gibibytes| NonZero::new(u64::try_from(gibibytes).ok()?.checked_mul(GIB)?)),
            (bytes, _) => bytes,
        };
        let kind = match machine.boot.kind {
            Some(kind) => kind.clone(),
            None => DiskKind { name: boot_disk_kind(machine.size.name(PROVIDER)?).to_owned(), .. },
        };
        boot_volume(PROVIDER, bytes, Some(kind))
    }

    async fn has_public_address(&self, machine: &MachineOrder<'_>) -> Result<bool, ProviderError> { Ok(machine.launch::<Launch>().is_some_and(|launch| launch.external_ip)) }

    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        const PLACED: &str = "Google Cloud keeps it in the multi-region nearest to the disk, which costs more, unless the snapshot settings of the project name a region";
        match order {
            Order::Server(machine) => self.offer(machine, at).await.map(|offer| offer.estimate),
            Order::Disk(disk) => meters(self, at).await.map(|meters| disk_price(&meters, &disk)),
            Order::Snapshot => metered(self, "Storage PD Snapshot", at).await.map(|stored| stored.omit([PLACED.to_owned()])),
            Order::Image => metered(self, "Storage Image", at).await,
            Order::Address(AddressFamily::Ipv6(_)) => Ok(Estimate::free(&order.to_string())),
            Order::PublicAddress => metered(self, "External IP Charge on a Standard VM", at).await,
            Order::Address(AddressFamily::Ipv4) => metered(self, "Static Ip Charge", at).await,
        }
    }
}

// --- [PRICES]

async fn meters(project: &Project, at: Timestamp) -> Result<Arc<Meters>, ProviderError> { Meters::read(&project.client, "6F81-5844-456A", project.region()?, at).await }

async fn metered(project: &Project, meter: &str, at: Timestamp) -> Result<Estimate, ProviderError> { meters(project, at).await.map(|meters| meters.estimate(meter)) }

fn disk_price(meters: &Meters, disk: &DiskOrder<'_>) -> Estimate {
    let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str());
    let family = match kind.strip_prefix("pd-") {
        Some("standard") => "Storage PD".to_owned(),
        Some("ssd") => "SSD backed PD".to_owned(),
        Some(family) => format!("{family} PD"),
        None => kind.to_owned(),
    };
    let family = if is_regional(disk) { format!("Regional {family}") } else { family };
    let capacity = meters.estimate(&format!("{family} Capacity")).of_bytes(disk.bytes);
    match Performance::billed(disk) {
        None => capacity.omit([format!("{kind} is billed for its performance too, and the order states none that is known")]),
        Some(Performance { iops, throughput }) => {
            let billed = [("IOPS", iops), ("Throughput", throughput)].into_iter().filter(|(_, units)| *units > 0);
            iter::once(capacity).chain(billed.map(|(rate, units)| meters.estimate(&format!("{family} {rate}")).times(units.into()))).sum()
        }
    }
}

fn hourly(meters: &Meters, machine: &MachineType, hardware: &Hardware) -> Estimate {
    let name = machine.name.as_deref().unwrap_or_default();
    let unknown = || Estimate { omissions: vec![format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part")], .. };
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
