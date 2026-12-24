use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use bytesize::{GIB, MIB};
use futures::future;
use google_cloud_compute_v1::client::{MachineTypes, Projects, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{MachineType, machine_type};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use zirbana_accounts::google::{Client, optional};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_costs::prices::Sku;
use zirbana_costs::prices::google::Skus;

use super::{Availability, Charge, Location, LocationKind, Offer, Period, Price, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::google::{Machines, Zone};
use crate::{quotas, reservations};

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const CURRENCY: &str = "USD";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
struct Catalog(Arc<[Sku]>);

struct Rate<'catalog> {
    subject: &'catalog str,
    group: &'catalog str,
    dimension: &'catalog str,
    amount: Decimal,
    units: Decimal,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(machines: &Machines, at: Timestamp) -> Result<Offer, ProviderError> {
    let client = &machines.zone.client;
    let provider = Provider::Google;
    let described = machine_type(&machines.zone, &machines.machine_type);
    let zone = async {
        let zones = client.open(async |credentials| Zones::builder().with_credentials(credentials).build().await).await?;
        zones.get().set_project(&machines.zone.project).set_zone(&machines.zone.name).send().await.map_err(ProviderError::sdk(provider, "read the Compute Engine zone"))
    };
    let project = async {
        let projects = client.open(async |credentials| Projects::builder().with_credentials(credentials).build().await).await?;
        projects.get().set_project(&machines.zone.project).send().await.map_err(ProviderError::sdk(provider, "read project-wide quotas"))
    };
    let (described, zone, project) = future::join3(described, zone, project).await;
    let region = zone.as_ref().ok().and_then(|zone| zone.region.as_deref()).and_then(|name| name.rsplit('/').next());
    let region = region.filter(|name| !name.is_empty());
    let kind = LocationKind::Zone { region: region.map(str::to_owned) };
    let id = zone.as_ref().ok().and_then(|zone| zone.name.clone()).unwrap_or_else(|| machines.zone.name.clone());
    let (found, custom) = match described? {
        Some(found) => (found, false),
        None => match custom_machine_type(&machines.machine_type) {
            Some(shape) => (shape, true),
            None => {
                zone?;
                return Ok(Offer { locations: [Location { kind, id, availability: Availability::Unavailable }].into(), ..Offer::new(provider, machines.machine_type.clone()) });
            }
        },
    };
    let name = found.name.as_deref().unwrap_or(&machines.machine_type);
    let hardware = hardware(&found);
    let storage = found.maximum_persistent_disks_size_gb.and_then(|maximum| {
        Some(Storage::AttachmentLimit { total_bytes: u64::try_from(maximum).ok()?.checked_mul(GIB)?, devices: found.maximum_persistent_disks.and_then(|count| u32::try_from(count).ok()) })
    });
    let state = found.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref());
    let availability = match (zone.as_ref().ok().and_then(|zone| zone.status.as_ref()), state) {
        (Some(Status::Down), _) | (_, Some(State::Obsolete | State::Deleted)) => Availability::Unavailable,
        (Some(Status::Up), None | Some(State::Active | State::Deprecated)) if !custom => Availability::Offered,
        _ => Availability::Unknown,
    };
    let account = project.as_ref().ok().and_then(|project| project.name.as_deref().filter(|account| !account.is_empty()).map(|account| (project, account)));
    let (applied, reservations, price) = match (account, region) {
        _ if availability == Availability::Unavailable => (Ok(Vec::new()), Ok(Vec::new()), Ok(None)),
        (Some((held, confirmed)), Some(region)) => {
            let place = Zone { project: confirmed.to_owned(), ..machines.zone.clone() };
            let applied = quotas::google::read(client, held, confirmed, region, &found, at);
            future::join3(applied, reservations::google::read(&place, name, &found.accelerators, at), async { price(client, &found, &hardware, region).await.map(Some) }).await
        }
        _ => {
            let unread = ProviderError::sdk(provider, "read quotas and prices")("the provider did not confirm the project ID and the zone's region");
            (Err(unread), Ok(Vec::new()), Ok(None))
        }
    };
    let (quotas, failures): (Vec<_>, Vec<_>) = applied.unwrap_or_else(|error| vec![Err(error)]).into_iter().partition_result();
    let availability = if availability == Availability::Offered && !found.accelerators.is_empty() && !failures.is_empty() { Availability::Unknown } else { availability };
    let (prices, price_warnings) = match price {
        Ok(price) => (price.into_iter().collect(), Vec::new()),
        Err(error) => (Vec::new(), vec![error.to_string()]),
    };
    let warnings = zone
        .as_ref()
        .err()
        .into_iter()
        .chain(project.as_ref().err())
        .chain(&failures)
        .chain(reservations.as_ref().err())
        .map(ToString::to_string)
        .chain(
            found
                .bundled_local_ssds
                .as_ref()
                .and_then(|disks| disks.partition_count)
                .filter(|&count| count > 0)
                .map(|count| format!("Compute Engine reports {count} local SSD partitions with no capacity per partition")),
        )
        .chain((found.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned()))
        .chain(custom.then(|| format!("Compute Engine does not list custom machine type {name} in machineTypes.get; zone support and shape validity are unconfirmed")))
        .collect();
    Ok(Offer {
        hardware,
        quotas,
        reservations: reservations.unwrap_or_default(),
        storage,
        locations: [Location { kind, id, availability }].into(),
        prices,
        warnings,
        price_warnings,
        ..Offer::new(provider, name.to_owned())
    })
}

async fn price(client: &Client, machine: &MachineType, hardware: &Hardware, region: &str) -> Result<Price, ProviderError> {
    let name = machine.name.as_deref().unwrap_or_default();
    let unpriced = |reason| ProviderError::configuration(Provider::Google, name, reason);
    if machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count).is_some_and(|count| count > 0) {
        return Err(unpriced("the billed capacity of the bundled local SSDs is unknown"));
    }
    let Catalog(skus) = client.cached(COMPUTE_ENGINE, async || Skus { client: client.clone() }.list(COMPUTE_ENGINE, None, CURRENCY).await.map(|skus| Catalog(skus.into()))).await?;
    let rates = skus
        .iter()
        .filter(|sku| sku.usage.as_deref() == Some("OnDemand") && sku.family.as_deref() == Some("Compute") && sku.regions.iter().any(|id| id == region))
        .filter_map(|sku| {
            let (subject, _) = sku.description.split_once(" running in ")?;
            let price = sku.prices.iter().max_by_key(|price| price.effective)?;
            let rate = price.tiers.iter().max_by_key(|tier| tier.usage_start)?;
            let units = price.base_units_per_unit?.checked_div(Duration::from_hours(1).as_secs().into())?;
            (rate.currency == CURRENCY && price.unit.rsplit('.').next() == Some("h")).then_some(Rate {
                subject,
                group: sku.group.as_deref()?,
                dimension: &price.base_unit,
                amount: rate.unit_price,
                units,
            })
        })
        .collect::<Vec<_>>();
    let parts = charges(&rates, name, machine, hardware).ok_or_else(|| unpriced("the regional catalog has no unique on-demand price for every part of the machine"))?;
    let product = format!("{name} ({}, {region})", parts.iter().map(|(subject, _)| subject).format(", "));
    Ok(Price::public(product, CURRENCY.to_owned(), parts.iter().map(|(_, amount)| amount).sum(), Charge::Usage, Period::Hour))
}

fn charges<'catalog>(rates: &[Rate<'catalog>], name: &str, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(&'catalog str, Decimal)>> {
    let cost = |rate: &Rate<'catalog>, quantity: Decimal| Some((rate.subject, rate.amount.checked_mul(quantity)?.checked_div(rate.units)?));
    let billed = |unit: &str, quantity, select: &dyn Fn(&Rate<'_>) -> bool| {
        let rate = rates.iter().filter(|rate| rate.dimension == unit && select(rate)).exactly_one().ok()?;
        cost(rate, quantity)
    };
    if matches!(name, "f1-micro" | "g1-small") {
        let group = name.replace('-', "");
        return Some(vec![billed("s", Decimal::ONE, &|rate| rate.group.eq_ignore_ascii_case(&group))?]);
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
        let matches = rates.iter().filter(|rate| rate.dimension == unit).filter_map(|rate| Some((family(rate.subject.strip_suffix(suffix)?)?, rate)));
        let (specificity, rate) = matches.max_set_by_key(|(specificity, _)| *specificity).into_iter().exactly_one().ok()?;
        Some((specificity, cost(rate, quantity)?))
    };
    let (cpu_series, cpu) = piece("s", " Core", cores)?;
    let (ram_series, ram) = piece("By.s", " Ram", normal)?;
    (cpu_series == ram_series).then_some(())?;
    let mut parts = vec![cpu, ram];
    if memory > normal {
        parts.push(billed("By.s", memory - normal, &|rate| rate.subject == "Custom Extended Instance Ram")?);
    }
    if series == "m2" {
        parts.push(billed("s", cores, &|rate| rate.subject == "Memory Optimized Upgrade Premium for Memory-optimized Instance Core")?);
        parts.push(billed("By.s", memory, &|rate| rate.subject == "Memory Optimized Upgrade Premium for Memory-optimized Instance Ram")?);
    }
    let model = |text: &str| text.to_ascii_lowercase().split(['-', ' ']).filter(|word| !matches!(*word, "tesla" | "gpu" | "")).map(str::to_owned).collect::<BTreeSet<_>>();
    for unit in &machine.accelerators {
        let wanted = model(unit.guest_accelerator_type.as_deref()?);
        let count = u32::try_from(unit.guest_accelerator_count?).ok()?;
        parts.push(billed("s", count.into(), &|rate| rate.group == "GPU" && model(rate.subject) == wanted)?);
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

pub(crate) async fn machine_type(zone: &Zone, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let types = zone.client.open(async |credentials| MachineTypes::builder().with_credentials(credentials).build().await).await?;
    optional(types.get().set_project(&zone.project).set_zone(&zone.name).set_machine_type(name).send().await, "read the Compute Engine machine type")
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
