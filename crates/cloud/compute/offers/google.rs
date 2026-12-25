use core::iter;
use std::collections::HashMap;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{TryStreamExt, future};
use google_cloud_billing_v1::model::Sku;
use google_cloud_compute_v1::client::{MachineTypes, Zones};
use google_cloud_compute_v1::model::MachineType;
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::machine_type::{Accelerators, Architecture};
use google_cloud_compute_v1::model::zone::Status;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::google::{covers, price, skus};
use zirbana_costs::prices::{Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::google::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const CURRENCY: &str = "USD";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (zone, region, name) = (zone_of(self, self.location())?, self.region()?, size.map(|size| size.name(PROVIDER)).transpose()?);
        let machines = async {
            match name {
                None => {
                    let types = self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone);
                    items(types.by_item()).map_ok(|machine| (machine, None)).try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine machine types"))
                }
                Some(name) => {
                    let custom = || Some((custom_machine_type(name)?, Some(format!("Compute Engine does not list custom machine type {name}, so its shape and zone are unconfirmed"))));
                    Ok(machine_type(self, zone, name).await?.map(|machine| (machine, None)).or_else(custom).into_iter().collect())
                }
            }
        };
        let status = async {
            let found = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            found.map(|found| found.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let (machines, status, catalog) = Box::pin(future::join3(machines, status, skus(&self.client, COMPUTE_ENGINE, CURRENCY))).await;
        let machines: Vec<(MachineType, Option<String>)> = machines?;
        let meters = catalog.as_ref().map(|skus| on_demand(skus, region).map(|sku| (meter(&sku.description), sku)).into_group_map());
        let offers = machines.into_iter().map(|(machine, unlisted)| {
            let availability = match (machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()), status.as_ref()) {
                (Some(State::Obsolete | State::Deleted), _) | (_, Ok(Some(Status::Down))) => Availability::Unavailable,
                (None | Some(State::Active | State::Deprecated), Ok(Some(Status::Up))) if unlisted.is_none() => Availability::Offered,
                _ => Availability::Unknown,
            };
            let hardware = hardware(&machine);
            let limit = machine.maximum_persistent_disks_size_gb.and_then(|maximum| u64::try_from(maximum).ok()?.checked_mul(GIB));
            let quoted = meters.as_ref().map_err(ToString::to_string).and_then(|meters| hourly(meters, &machine, &hardware));
            let shared = (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned());
            Offer {
                provider: PROVIDER,
                name: machine.name.unwrap_or_default(),
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: zone.to_owned(), availability }].into(),
                prices: quoted.iter().cloned().collect(),
                warnings: status.as_ref().err().map(ToString::to_string).into_iter().chain(unlisted).chain(shared).collect(),
                price_warnings: quoted.err().into_iter().collect(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let region = self.region()?;
        let subject = match kind.unwrap_or("pd-standard") {
            "pd-standard" => "Storage PD Capacity",
            "pd-balanced" => "Balanced PD Capacity",
            "pd-ssd" => "SSD backed PD Capacity",
            "pd-extreme" => "Extreme PD Capacity",
            "hyperdisk-balanced" => "Hyperdisk Balanced Capacity",
            "hyperdisk-balanced-high-availability" => "Hyperdisk Balanced High Availability Capacity",
            "hyperdisk-extreme" => "Hyperdisk Extreme Capacity",
            "hyperdisk-ml" => "Hyperdisk ML Capacity",
            "hyperdisk-throughput" => "Hyperdisk Throughput Capacity",
            kind => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("the price list names no rate per GiB for this disk type"))),
        };
        let (catalog, subject) = (skus(&self.client, COMPUTE_ENGINE, CURRENCY).await?, meter(subject));
        on_demand(&catalog, region).filter(|sku| meter(&sku.description) == subject).map(price).collect()
    }
}

// --- [METERS]

fn on_demand<'catalog>(skus: &'catalog [Sku], region: &str) -> impl Iterator<Item = &'catalog Sku> {
    skus.iter().filter(move |sku| sku.category.as_ref().is_some_and(|category| category.usage_type == "OnDemand") && covers(sku, region))
}

fn meter(description: &str) -> String {
    let subject = description.split_once(" in ").map_or(description, |(subject, _)| subject).to_ascii_lowercase();
    let words = subject.split_whitespace().map(|word| word.trim_end_matches("instance")).filter(|word| !matches!(*word, "amd" | "arm" | "running"));
    words.map(|word| if word == "plus" { "mega" } else { word }).collect()
}

fn hourly_cost(sku: &Sku, quantity: Decimal) -> Result<Decimal, String> {
    let Price { amount, product, .. } = price(sku).map_err(|error| error.to_string())?;
    let base_units = sku.pricing_info.last().and_then(|info| Decimal::from_f64(info.pricing_expression.as_ref()?.base_unit_conversion_factor));
    let cost = base_units.and_then(|base_units| amount.checked_mul(quantity)?.checked_mul(Decimal::from(3_600))?.checked_div(base_units));
    cost.ok_or_else(|| format!("{product}: no hourly cost follows from its unit"))
}

fn hourly(meters: &HashMap<String, Vec<&Sku>>, machine: &MachineType, hardware: &Hardware) -> Result<Price, String> {
    let name = machine.name.as_deref().unwrap_or_default();
    let parts = parts(machine, hardware).ok_or_else(|| format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part"))?;
    let costs = parts.iter().map(|(subject, quantity)| match meters.get(&meter(subject)).map(Vec::as_slice) {
        Some([sku]) => hourly_cost(sku, *quantity),
        _ => Err(format!("The regional catalog has no single on-demand price of {subject} for {name}")),
    });
    let amount = costs.sum::<Result<_, _>>()?;
    let product = format!("{name} ({})", parts.iter().map(|(subject, _)| subject).format(", "));
    Ok(Price { product, currency: CURRENCY.to_owned(), amount, period: Period::Hour, .. })
}

// --- [PRICE_LIST]

fn parts(machine: &MachineType, hardware: &Hardware) -> Option<Vec<(String, Decimal)>> {
    let name = machine.name.as_deref()?;
    let words = name.split('-').collect::<Vec<_>>();
    let vcpus = Decimal::from(hardware.vcpus?);
    let chips = chips(name).map(Decimal::from);
    let whole = match words.as_slice() {
        ["f1", ..] => Some(("Micro Instance with burstable CPU", Some(Decimal::ONE))),
        ["g1", ..] => Some(("Small Instance with 1 VCPU", Some(Decimal::ONE))),
        ["g4", ..] if shares_card(machine) => Some(("1/8 vGPU no lssd", Some(vcpus / Decimal::from(6)))),
        ["ct5l" | "ct5lp", ..] => Some(("TpuV5e", chips)),
        ["ct5p", ..] => Some(("TpuV5p", chips)),
        ["ct6e", ..] => Some(("TpuV6e", chips)),
        ["tpu7x", ..] => Some(("TPU7x", chips)),
        _ => None,
    };
    match whole {
        Some((subject, units)) => Some(vec![(subject.to_owned(), units?)]),
        None => components(machine, name, &words, vcpus, Decimal::from(hardware.memory_bytes?)),
    }
}

fn components(machine: &MachineType, name: &str, words: &[&str], vcpus: Decimal, memory: Decimal) -> Option<Vec<(String, Decimal)>> {
    let series = words.first()?.to_ascii_uppercase();
    let family = family(&series, words)?;
    let class = if words.contains(&"custom") { format!("{family} Custom").trim_start().to_owned() } else { family.to_owned() };
    let premium = (series == "M2").then(|| format!("Memory Optimized Upgrade Premium for {family}"));
    let cores = shared_cores(name).unwrap_or(vcpus);
    let ceiling = if family.is_empty() { Decimal::new(65, 1) } else { Decimal::from(8) } * cores * Decimal::from(GIB);
    let included = if name.ends_with("-ext") { memory.min(ceiling) } else { memory };
    let extended = (format!("{class} Extended Ram"), memory - included);
    let disk = match series.as_str() {
        "A2" | "A3" | "C3" | "C3D" => "SSD backed Local Storage".to_owned(),
        _ => format!("{family} Local SSD"),
    };
    let disk = (disk, Decimal::from(bundled_gibibytes(machine)?) * Decimal::from(GIB));
    let rated = iter::once(class).chain(premium).flat_map(|group| [(format!("{group} Core"), cores), (format!("{group} Ram"), included)]);
    let cards = machine.accelerators.iter().map(|unit| Some((card(unit.guest_accelerator_type.as_deref()?)?.to_owned(), Decimal::from(unit.guest_accelerator_count?))));
    let used = rated.chain([extended, disk]).filter(|(_, quantity)| !quantity.is_zero());
    used.map(Some).chain(cards).collect()
}

fn family<'series>(series: &'series str, words: &[&str]) -> Option<&'series str> {
    match words {
        ["custom", ..] | ["n1", "custom", ..] => Some(""),
        ["n1", "megamem" | "ultramem", ..] | ["m1" | "m2", ..] => Some("Memory-optimized"),
        ["n1", ..] => Some("N1 Predefined"),
        ["c2", ..] => Some("Compute optimized"),
        ["m3", ..] => Some("M3 Memory-optimized"),
        ["m4", "ultramem", "224", ..] => Some("M4Ultramem224"),
        ["m4n", "ultramem", "224", ..] => Some("M4NUltramem224"),
        ["h4d", "megamem", ..] => Some("H4D-Megamem-192"),
        ["z4d", _, _, "highlssd", ..] => Some("Z4D-HIGHMEM-HIGHLSSD"),
        ["z4d", _, _, "standardlssd", ..] => Some("Z4D-HIGHMEM-STANDARDLSSD"),
        ["a3", "megagpu", ..] => Some("A3Plus"),
        ["a3", "ultragpu", ..] => Some("A3Ultra"),
        ["a3", "highgpu", ..]
        | ["a2" | "c2d" | "c3" | "c3d" | "c4" | "c4a" | "c4d" | "c4n" | "e2" | "g2" | "g4" | "h3" | "h4d" | "m4" | "m4n" | "n2" | "n2d" | "n4" | "n4a" | "n4d" | "t2a" | "t2d" | "z3" | "z4m", ..] =>
            Some(series),
        _ => None,
    }
}

fn card(kind: &str) -> Option<&'static str> {
    match kind {
        "nvidia-tesla-a100" => Some("Nvidia Tesla A100 GPU"),
        "nvidia-a100-80gb" => Some("Nvidia Tesla A100 80GB GPU"),
        "nvidia-h100-80gb" => Some("Nvidia H100 80GB GPU"),
        "nvidia-h100-mega-80gb" => Some("Nvidia H100 80GB Mega GPU"),
        "nvidia-h200-141gb" => Some("H200 141GB GPU"),
        "nvidia-l4" => Some("Nvidia L4 GPU"),
        "nvidia-rtx-pro-6000" => Some("RTX 6000 96GB"),
        _ => None,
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

// --- [SPECIFICATIONS]

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        optional(types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await, "read the Compute Engine machine type")
    };
    project.client.cached(&format!("{}/{zone}/{name}", project.id), read).await
}

pub(crate) fn custom_machine_type(name: &str) -> Option<MachineType> {
    let (_, shape) = name.split_once("custom-")?;
    let (cpus, memory) = shape.strip_suffix("-ext").unwrap_or(shape).split_once('-')?;
    let shared = shared_cores(name).is_some();
    let cpus: i32 = if shared { 2 } else { cpus.parse().ok()? };
    let cards = match cpus {
        24 => 2,
        48 => 4,
        96 => 8,
        _ => 1,
    };
    let cards = name.starts_with("g2-").then(|| Accelerators::new().set_guest_accelerator_type("nvidia-l4").set_guest_accelerator_count(cards));
    Some(MachineType::new().set_name(name).set_guest_cpus(cpus).set_memory_mb(memory.parse::<i32>().ok()?).set_is_shared_cpu(shared).set_accelerators(cards))
}

pub(crate) fn hardware(found: &MachineType) -> Hardware {
    let mut cards = found.accelerators.iter().filter(|unit| unit.guest_accelerator_type.as_deref().is_none_or(|kind| kind.starts_with("nvidia-")));
    let gpus = cards.try_fold(0_u32, |total, unit| total.checked_add(unit.guest_accelerator_count?.try_into().ok()?));
    Hardware {
        gpus: gpus.filter(|_| !shares_card(found)),
        architectures: found.architecture.iter().filter(|arch| **arch != Architecture::Unspecified).filter_map(Architecture::name).map(architecture).collect(),
        ..Hardware::sized(found.guest_cpus, found.memory_mb)
    }
}

fn shares_card(machine: &MachineType) -> bool { machine.name.as_deref().is_some_and(|name| name.starts_with("g4-")) && machine.guest_cpus.is_some_and(|cpus| cpus < 48) }

pub(crate) fn chips(name: &str) -> Option<u32> { name.split('-').find_map(|word| word.strip_suffix('t')?.parse().ok()) }

pub(crate) fn bundled_gibibytes(machine: &MachineType) -> Option<u64> {
    let name = machine.name.as_deref()?;
    let size = match (name.split('-').next()?, name.ends_with("-metal")) {
        ("z4m", _) => 14_000,
        ("z4d", true) => 7_000,
        ("z3", true) => 6_000,
        ("z4d", false) => 3_500,
        ("c4" | "c4d", true) | ("z3", false) => 3_000,
        _ => 375,
    };
    machine.bundled_local_ssds.as_ref().map_or(Some(0), |disks| u64::try_from(disks.partition_count?).ok()?.checked_mul(size))
}
