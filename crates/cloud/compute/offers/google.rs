use core::iter;
use std::collections::HashMap;
use std::error::Report;

use async_trait::async_trait;
use bytesize::{GB, GIB};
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
use zirbana_accounts::compute_engine::zone_of;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::google::{covers, price, skus};
use zirbana_costs::prices::{Measure, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::google::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const CURRENCY: &str = "USD";

// --- [TYPES] ---------------------------------------------------------------------------

struct Meters<'catalog> {
    families: Vec<String>,
    sold: HashMap<String, Vec<&'catalog Sku>>,
}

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
                    let custom = || Some((custom_machine_type(name)?, Some(format!("the zone answers no machine type {name}, so its shape and availability are unconfirmed"))));
                    Ok(listed(self, zone, name).await?.map(|machine| (machine, None)).or_else(custom).into_iter().collect())
                }
            }
        };
        let status = async {
            let found = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            found.map(|found| found.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let (machines, status, catalog) = Box::pin(future::join3(machines, status, skus(&self.client, COMPUTE_ENGINE, CURRENCY))).await;
        let machines: Vec<(MachineType, Option<String>)> = machines?;
        let meters = catalog.as_ref().map(|skus| Meters::new(skus, region));
        let offers = machines.into_iter().map(|(machine, unlisted)| {
            let availability = match (machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()), status.as_ref()) {
                (Some(State::Obsolete | State::Deleted), _) | (_, Ok(Some(Status::Down))) => Availability::Unavailable,
                (None | Some(State::Active | State::Deprecated), Ok(Some(Status::Up))) if unlisted.is_none() => Availability::Offered,
                _ => Availability::Unknown,
            };
            let hardware = hardware(&machine);
            let limit = machine.maximum_persistent_disks_size_gb.and_then(|maximum| u64::try_from(maximum).ok()?.checked_mul(GIB));
            let quoted = meters.as_ref().map_err(|error| Report::new(error).to_string()).and_then(|meters| meters.hourly(&machine, &hardware));
            let shared = (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned());
            Offer {
                provider: PROVIDER,
                name: machine.name.unwrap_or_default(),
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: zone.to_owned(), availability }].into(),
                prices: quoted.iter().cloned().collect(),
                warnings: status.as_ref().err().map(|error| Report::new(error).to_string()).into_iter().chain(unlisted).chain(shared).collect(),
                price_warnings: quoted.err().into_iter().collect(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let (region, kind) = (self.region()?, kind.unwrap_or("pd-standard"));
        let subject = match kind.strip_prefix("pd-") {
            Some("standard") => "Storage PD Capacity".to_owned(),
            Some("ssd") => "SSD backed PD Capacity".to_owned(),
            Some(tier) => format!("{tier} PD Capacity"),
            None => format!("{kind} Capacity"),
        };
        let catalog = skus(&self.client, COMPUTE_ENGINE, CURRENCY).await?;
        let prices = Meters::new(&catalog, region).of(&subject).iter().copied().map(price).collect::<Result<Vec<_>, _>>()?;
        (!prices.is_empty()).then_some(prices).ok_or_else(|| PROVIDER.refuse(kind, Refusal::Unsupported("the price list names no rate per GiB for this disk type in the region")))
    }
}

impl<'catalog> Meters<'catalog> {
    fn new(skus: &'catalog [Sku], region: &str) -> Self {
        let on_demand = skus.iter().filter(|sku| sku.category.as_ref().is_some_and(|category| category.usage_type == "OnDemand"));
        let named = on_demand.map(|sku| (meter(&sku.description), sku)).collect::<Vec<_>>();
        let families = named.iter().filter_map(|(subject, _)| subject.strip_suffix("core")).unique().map(str::to_owned).collect();
        Self { families, sold: named.into_iter().filter(|(_, sku)| covers(sku, region)).into_group_map() }
    }

    fn of(&self, subject: &str) -> &[&'catalog Sku] { self.sold.get(&meter(subject)).map_or(&[], Vec::as_slice) }

    fn hourly(&self, machine: &MachineType, hardware: &Hardware) -> Result<Price, String> {
        let name = machine.name.as_deref().unwrap_or_default();
        let parts = self.parts(machine, hardware).ok_or_else(|| format!("The public price list has no on-demand rate for {name}, or Compute Engine describes it in part"))?;
        let costs = parts.iter().map(|(subject, quantity)| match self.of(subject) {
            [sku] => hourly_cost(sku, *quantity),
            _ => Err(format!("The regional catalog has no single on-demand price of {subject} for {name}")),
        });
        let amount = costs.sum::<Result<_, _>>()?;
        let product = format!("{name} ({})", parts.iter().map(|(subject, _)| subject).format(", "));
        Ok(Price { product, currency: CURRENCY.to_owned(), amount, period: Period::Hour, .. })
    }

    fn parts(&self, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(String, Decimal)>> {
        let name = machine.name.as_deref()?;
        let words = name.split('-').collect::<Vec<_>>();
        let vcpus = Decimal::from(hardware.vcpus?);
        let whole = match (words.as_slice(), chips(name)) {
            (["f1", ..], _) => Some(("Micro Instance with burstable CPU".to_owned(), Decimal::ONE)),
            (["g1", ..], _) => Some(("Small Instance with 1 VCPU".to_owned(), Decimal::ONE)),
            (["ct5l" | "ct5lp", ..], Some(chips)) => Some(("TpuV5e".to_owned(), chips.into())),
            ([series, ..], Some(chips)) => Some((series.replacen("ct", "TpuV", 1), chips.into())),
            _ => shares_card(machine).then(|| ("1/8 vGPU no lssd".to_owned(), vcpus / Decimal::from(6))),
        };
        match whole {
            Some(part) => Some(vec![part]),
            None => self.components(machine, &words, vcpus, Decimal::from(hardware.memory_bytes?)),
        }
    }

    fn components(&self, machine: &MachineType, words: &[&str], vcpus: Decimal, memory: Decimal) -> Option<Vec<(String, Decimal)>> {
        let family = self.family(words)?;
        let cores = shared_cores(machine.name.as_deref()?).or_else(|| (machine.is_shared_cpu != Some(true)).then_some(vcpus))?;
        let ceiling = if family == "custom" { Decimal::new(65, 1) } else { Decimal::from(8) } * cores * Decimal::from(GIB);
        let included = if words.ends_with(&["ext"]) { memory.min(ceiling) } else { memory };
        let premium = words.starts_with(&["m2"]).then(|| format!("Memory Optimized Upgrade Premium for {family}"));
        let rated = iter::once(family.to_owned()).chain(premium).flat_map(|group| [(format!("{group} Core"), cores), (format!("{group} Ram"), included)]);
        let disk = match words {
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

    fn family(&self, words: &[&str]) -> Option<&str> {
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
                self.families.iter().map(String::as_str).filter(|family| is_spelled(family)).max_by_key(|family| family.len())
            }
            [] => None,
        }
    }
}

fn meter(description: &str) -> String {
    let subject = description.split_once(" in ").map_or(description, |(subject, _)| subject).to_ascii_lowercase();
    let words = subject.split(|letter: char| !letter.is_ascii_alphanumeric()).map(|word| word.trim_end_matches("instance"));
    words.filter(|word| !matches!(*word, "amd" | "arm" | "gpu" | "nvidia" | "running" | "tesla")).map(|word| if word == "plus" { "mega" } else { word }).collect()
}

fn hourly_cost(sku: &Sku, quantity: Decimal) -> Result<Decimal, String> {
    let Price { amount, product, measure, period, .. } = price(sku).map_err(|error| Report::new(error).to_string())?;
    let unit = match measure {
        Measure::Item => 1,
        Measure::Gibibyte => GIB,
        Measure::Gigabyte => GB,
    };
    let hours = match period {
        Period::Hour => Some(1),
        Period::Month => Some(730),
        _ => None,
    };
    let cost = hours.and_then(|hours| amount.checked_mul(quantity)?.checked_div(Decimal::from(unit) * Decimal::from(hours)));
    cost.ok_or_else(|| format!("{product}: no hourly cost follows from its unit"))
}

// --- [SPECIFICATIONS]

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    Ok(listed(project, zone, name).await?.or_else(|| custom_machine_type(name)))
}

async fn listed(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        optional(types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await, "read the Compute Engine machine type")
    };
    project.client.cached(&format!("{}/{zone}/{name}", project.id), read).await
}

fn custom_machine_type(name: &str) -> Option<MachineType> {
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

fn shared_cores(name: &str) -> Option<Decimal> {
    let kind = name.strip_prefix("e2-")?;
    match kind.strip_prefix("custom-").unwrap_or(kind).split('-').next()? {
        "micro" => Some(Decimal::new(25, 2)),
        "small" => Some(Decimal::new(5, 1)),
        "medium" => Some(Decimal::ONE),
        _ => None,
    }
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
        ("z4m", _) => Some(14_000),
        ("z4d", true) => Some(7_000),
        ("z3", true) => Some(6_000),
        ("z4d", false) => Some(3_500),
        ("c4" | "c4d", true) | ("z3", false) => Some(3_000),
        ("a2" | "a3" | "c3" | "c3d" | "c4" | "c4a" | "c4d" | "c4n" | "g4" | "h4d", false) => Some(375),
        _ => None,
    };
    machine.bundled_local_ssds.as_ref().map_or(Some(0), |disks| u64::try_from(disks.partition_count?).ok()?.checked_mul(size?))
}
