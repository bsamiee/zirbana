use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::{GIB, MIB};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future};
use google_cloud_compute_v1::client::{MachineTypes, Projects, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{MachineType, machine_type};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use zirbana_accounts::compute_engine::{last, zone_of};
use zirbana_accounts::google::{Client, Project, items, optional};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::google::{CatalogEntry, Skus};
use zirbana_costs::prices::{Charge, Measure, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::google::PROVIDER;
use crate::quotas::Quota;
use crate::reservations::Reservation;
use crate::{quotas, reservations};

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const CURRENCY: &str = "USD";

// --- [TYPES] ---------------------------------------------------------------------------

struct Meter<'catalog> {
    subject: &'catalog str,
    group: &'catalog str,
    entry: &'catalog CatalogEntry,
}

impl Meter<'_> {
    fn measures(&self, unit: &str) -> bool { self.entry.sku.rates.last().is_none_or(|price| price.base_unit == unit && price.unit.rsplit('.').next() == Some("h")) }

    fn hourly_cost(&self, quantity: Decimal) -> Result<Decimal, String> {
        let sku = &self.entry.sku;
        let unknown = |reason: &str| format!("{} ({}): {reason}", sku.description, sku.id);
        let price = sku.rates.last().ok_or_else(|| self.entry.price_error.as_ref().map_or_else(|| unknown("missing price"), ToString::to_string))?;
        let tiers = &price.tiers;
        let last = tiers.last().ok_or_else(|| unknown("missing rates"))?;
        let ordered = tiers.iter().is_sorted_by(|left, right| left.usage_start < right.usage_start);
        let flat = tiers.iter().skip_while(|tier| tier.unit_price.is_zero()).all(|tier| tier.unit_price == last.unit_price);
        (ordered && flat && tiers.iter().all(|tier| tier.currency == CURRENCY && tier.usage_start >= Decimal::ZERO))
            .then_some(())
            .ok_or_else(|| unknown("usage tiers have no single public USD rate"))?;
        let hour = Decimal::from(Duration::from_hours(1).as_secs());
        let units = price.base_units_per_unit.and_then(|factor| factor.checked_div(hour)).ok_or_else(|| unknown("missing unit conversion"))?;
        last.unit_price.checked_mul(quantity).and_then(|cost| cost.checked_div(units)).ok_or_else(|| unknown("hourly cost out of range"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    fn offers(&self, _: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> {
        let listed = async move {
            let zone = zone_of(self, self.location())?;
            let region = zone.rsplit_once('-').map_or(zone, |(region, _)| region);
            let types = self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone);
            let rows = items(types.by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine machine types"));
            Ok::<_, ProviderError>(rows.and_then(async move |machine| {
                let place = Location { kind: LocationKind::Zone { region: Some(region.to_owned()) }, id: zone.to_owned(), availability: availability(&machine) };
                Ok(described(&self.client, &machine, region, place).await)
            }))
        };
        listed.into_stream().try_flatten().boxed()
    }

    async fn offer(&self, size: &Size, _: Timestamp) -> Result<Offer, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let zones = self.client.open(Zones::builder()).await?;
        let found = async { zones.get().set_project(&self.id).set_zone(zone).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone")) };
        let (listed, found) = future::join(machine_type(self, zone, name), found).await;
        let region = found.as_ref().ok().and_then(|found| last(found.region.as_deref()));
        let place = |availability| Location { kind: LocationKind::Zone { region: region.clone() }, id: zone.to_owned(), availability };
        let (machine, custom) = match listed? {
            Some(machine) => (machine, false),
            None => match custom_machine_type(name) {
                Some(shape) => (shape, true),
                None => {
                    found?;
                    return Ok(Offer { locations: [place(Availability::Unavailable)].into(), ..Offer::new(PROVIDER, name.to_owned()) });
                }
            },
        };
        let availability = match (found.as_ref().ok().and_then(|found| found.status.as_ref()), availability(&machine)) {
            (Some(Status::Down), _) | (_, Availability::Unavailable) => Availability::Unavailable,
            (Some(Status::Up), offered) if !custom => offered,
            _ => Availability::Unknown,
        };
        let offer = described(&self.client, &machine, region.as_deref().unwrap_or_default(), place(availability)).await;
        let unlisted = custom.then(|| format!("Compute Engine does not list custom machine type {name} in machineTypes.get; zone support and shape validity are unconfirmed"));
        Ok(Offer { warnings: offer.warnings.iter().cloned().chain(found.err().map(|error| error.to_string())).chain(unlisted).collect(), ..offer })
    }

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let region = zone.rsplit_once('-').map_or(zone, |(region, _)| region);
        let machine = machine_type(self, zone, name).await?.or_else(|| custom_machine_type(name)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
        let projects = self.client.open(Projects::builder()).await?;
        let project = projects.get().set_project(&self.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read project-wide quotas"))?;
        let (quotas, failures): (Vec<_>, Vec<_>) = quotas::google::read(self, &project, region, &machine, at).await?.into_iter().partition_result();
        Ok((quotas, failures.iter().map(ToString::to_string).collect()))
    }

    async fn reservations(&self, size: &Size, at: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let accelerators = machine_type(self, zone, name).await?.map_or_default(|machine| machine.accelerators);
        reservations::google::read(self, zone, name, &accelerators, at).await
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let zone = zone_of(self, self.location())?;
        let region = zone.rsplit_once('-').map_or(zone, |(region, _)| region);
        let group = match kind.unwrap_or("pd-standard") {
            "pd-standard" => "PDStandard",
            "pd-ssd" => "SSD",
            kind => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("the catalog groups no single rate under this disk type"))),
        };
        let catalog = catalog(&self.client).await?;
        let rows = catalog
            .iter()
            .filter(|entry| entry.sku.group.as_deref() == Some(group) && entry.sku.usage.as_deref() == Some("OnDemand") && entry.covers(region) && !entry.sku.description.contains("Regional"));
        let quoted = rows.filter_map(|entry| {
            let rate = entry.sku.rates.last().filter(|rate| rate.unit == "GiBy.mo")?;
            let tier = rate.tiers.last()?;
            let price = Price::public(format!("{} ({})", entry.sku.description, entry.sku.id), tier.currency.clone(), tier.unit_price, Charge::Usage, Period::Month);
            Some(Price { measure: Measure::Gibibyte, ..price })
        });
        Ok(quoted.collect())
    }
}

fn availability(machine: &MachineType) -> Availability {
    match machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()) {
        Some(State::Obsolete | State::Deleted) => Availability::Unavailable,
        None | Some(State::Active | State::Deprecated) => Availability::Offered,
        Some(_) => Availability::Unknown,
    }
}

async fn described(client: &Client, machine: &MachineType, region: &str, place: Location) -> Offer {
    let hardware = hardware(machine);
    let storage = machine.maximum_persistent_disks_size_gb.and_then(|maximum| {
        Some(Storage::AttachmentLimit { total_bytes: u64::try_from(maximum).ok()?.checked_mul(GIB)?, devices: machine.maximum_persistent_disks.and_then(|count| u32::try_from(count).ok()) })
    });
    let price = match place.availability {
        Availability::Unavailable => None,
        _ => Some(price(client, machine, &hardware, region).await),
    };
    let partitions = machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count).filter(|&count| count > 0);
    let warnings = [
        partitions.map(|count| format!("Compute Engine reports {count} local SSD partitions with no capacity per partition")),
        (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned()),
    ];
    let (prices, price_warnings) = price.into_iter().partition_result();
    Offer { hardware, storage, locations: [place].into(), prices, warnings: warnings.into_iter().flatten().collect(), price_warnings, ..Offer::new(PROVIDER, machine.name.clone().unwrap_or_default()) }
}

async fn catalog(client: &Client) -> Result<Arc<[CatalogEntry]>, ProviderError> {
    let read = async || {
        let entries = Skus { client: client.clone() }.entries(COMPUTE_ENGINE, None, CURRENCY).await?;
        entries.try_collect::<Vec<_>>().await.map(Arc::from)
    };
    client.cached(COMPUTE_ENGINE, read).await
}

async fn price(client: &Client, machine: &MachineType, hardware: &Hardware, region: &str) -> Result<Price, String> {
    let name = machine.name.as_deref().unwrap_or_default();
    let unpriced = |reason: &str| format!("{name} in {region}: {reason}");
    if machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count).is_some_and(|count| count > 0) {
        return Err(unpriced("the billed capacity of the bundled local SSDs is unknown"));
    }
    let skus = catalog(client).await.map_err(|error| error.to_string())?;
    let meters = skus
        .iter()
        .filter_map(|entry| {
            let sku = &entry.sku;
            (sku.usage.as_deref() == Some("OnDemand") && sku.family.as_deref() == Some("Compute") && entry.covers(region)).then_some(())?;
            let (subject, _) = sku.description.split_once(" running in ")?;
            Some(Meter { subject, group: sku.group.as_deref()?, entry })
        })
        .collect::<Vec<_>>();
    let parts = components(&meters, name, machine, hardware).ok_or_else(|| unpriced("the regional catalog has no unique on-demand price for every part of the machine"))?;
    let amount = parts.iter().try_fold(Decimal::ZERO, |total, (meter, quantity)| total.checked_add(meter.hourly_cost(*quantity)?).ok_or_else(|| unpriced("the hourly cost is out of range")))?;
    let product = format!("{name} ({}, {region})", parts.iter().map(|(meter, _)| meter.subject).format(", "));
    Ok(Price::public(product, CURRENCY.to_owned(), amount, Charge::Usage, Period::Hour))
}

fn components<'catalog>(meters: &'catalog [Meter<'catalog>], name: &str, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(&'catalog Meter<'catalog>, Decimal)>> {
    let billed = |unit: &str, quantity, select: &dyn Fn(&Meter<'_>) -> bool| {
        let meter = meters.iter().filter(|meter| meter.measures(unit) && select(meter)).exactly_one().ok()?;
        Some((meter, quantity))
    };
    if matches!(name, "f1-micro" | "g1-small") {
        let group = name.replace('-', "");
        return Some(vec![billed("s", Decimal::ONE, &|meter| meter.group.eq_ignore_ascii_case(&group))?]);
    }
    let cores = match shared_cores(name) {
        Some(fraction) => fraction,
        None if machine.is_shared_cpu == Some(true) => return None,
        None => Decimal::from(hardware.vcpus?),
    };
    let memory = Decimal::from(hardware.memory_bytes?);
    let series = name.split('-').next()?;
    let custom = name.contains("custom-");
    let normal = match (name.ends_with("-ext"), series) {
        (false, _) => memory,
        (true, "n1" | "custom") => (cores * Decimal::new(65, 1) * Decimal::from(GIB)).min(memory),
        (true, _) => return None,
    };
    let compact = name.replace('-', "");
    let family = |label: &str| {
        let fixed = match series {
            "c2" => matches!(label, "Compute optimized" | "Compute optimized Instance"),
            "m1" | "m2" => label == "Memory-optimized Instance",
            "custom" | "n1" if custom => label == "Custom Instance",
            _ => {
                let text = label.strip_suffix("Instance")?.to_ascii_lowercase();
                let mut words = text.split_whitespace();
                let prefix = words.next()?.replace('-', "");
                let compatible = compact.starts_with(&prefix) && prefix.starts_with(series);
                return (compatible && words.clone().any(|word| word == "custom") == custom && !words.any(|word| matches!(word, "sole" | "extended"))).then_some(prefix.len());
            }
        };
        fixed.then_some(0)
    };
    let piece = |unit: &str, suffix: &str, quantity| {
        let matches = meters.iter().filter(|meter| meter.measures(unit)).filter_map(|meter| Some((family(meter.subject.strip_suffix(suffix)?)?, meter)));
        let (specificity, meter) = matches.max_set_by_key(|(specificity, _)| *specificity).into_iter().exactly_one().ok()?;
        Some((specificity, (meter, quantity)))
    };
    let (cpu_series, cpu) = piece("s", " Core", cores)?;
    let (ram_series, ram) = piece("By.s", " Ram", normal)?;
    (cpu_series == ram_series).then_some(())?;
    let mut parts = vec![cpu, ram];
    if memory > normal {
        parts.push(billed("By.s", memory - normal, &|meter| meter.subject == "Custom Extended Instance Ram")?);
    }
    if series == "m2" {
        parts.push(billed("s", cores, &|meter| meter.subject == "Memory Optimized Upgrade Premium for Memory-optimized Instance Core")?);
        parts.push(billed("By.s", memory, &|meter| meter.subject == "Memory Optimized Upgrade Premium for Memory-optimized Instance Ram")?);
    }
    let model = |text: &str| text.to_ascii_lowercase().split(['-', ' ']).filter(|word| !matches!(*word, "tesla" | "gpu" | "")).map(str::to_owned).collect::<BTreeSet<_>>();
    for unit in &machine.accelerators {
        let wanted = model(unit.guest_accelerator_type.as_deref()?);
        let count = u32::try_from(unit.guest_accelerator_count?).ok()?;
        parts.push(billed("s", count.into(), &|meter| meter.group == "GPU" && model(meter.subject) == wanted)?);
    }
    Some(parts)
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

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        optional(types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await, "read the Compute Engine machine type")
    };
    project.client.cached(&format!("{}/{zone}/{name}", project.id), read).await
}

pub(crate) fn custom_machine_type(name: &str) -> Option<MachineType> {
    let (family, shape) = name.split_once("custom-")?;
    (family.is_empty() || family.strip_suffix('-').is_some_and(|prefix| !prefix.is_empty() && prefix.bytes().all(|byte| byte.is_ascii_alphanumeric()))).then_some(())?;
    let shape = shape.strip_suffix("-ext").unwrap_or(shape);
    let (cpus, memory) = shape.split_once('-')?;
    let parse = |digits: &str| (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then(|| digits.parse::<i32>().ok()).flatten();
    let shared = shared_cores(name).is_some();
    (!shared || !name.ends_with("-ext")).then_some(())?;
    let (cpus, memory) = (if shared { 2 } else { parse(cpus)? }, parse(memory)?);
    (cpus > 0 && memory > 0).then(|| MachineType::new().set_name(name).set_guest_cpus(cpus).set_memory_mb(memory).set_is_shared_cpu(shared))
}

pub(crate) fn hardware(found: &MachineType) -> Hardware {
    Hardware {
        vcpus: found.guest_cpus.and_then(|count| u32::try_from(count).ok()).filter(|&count| count > 0),
        memory_bytes: found.memory_mb.and_then(|mib| u64::try_from(mib).ok()?.checked_mul(MIB)).filter(|&bytes| bytes > 0),
        gpus: found.accelerators.iter().try_fold(0_u32, |total, unit| total.checked_add(unit.guest_accelerator_count?.try_into().ok()?)),
        architectures: found
            .architecture
            .iter()
            .filter_map(|arch| match arch {
                machine_type::Architecture::Arm64 => Some(Arch::ARM64),
                machine_type::Architecture::X8664 => Some(Arch::Amd64),
                machine_type::Architecture::Unspecified => None,
                other => other.name().map(architecture),
            })
            .collect(),
        ..Hardware::default()
    }
}
