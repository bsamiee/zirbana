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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(machines: &Machines, at: Timestamp) -> Result<Offer, ProviderError> {
    let client = &machines.client;
    let provider = Provider::Google;
    let described = machine_type(client, &machines.zone, &machines.machine_type);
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
            let place = Zone { project: confirmed.to_owned(), name: machines.zone.name.clone() };
            let applied = quotas::google::read(client, held, confirmed, region, &found, at);
            future::join3(applied, reservations::google::read(client, &place, name, &found.accelerators, at), async { price(client, &found, &hardware, region).await.map(Some) }).await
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
    let bundles_disks = machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count).is_some_and(|count| count > 0);
    (!bundles_disks && !name.ends_with("-ext") && machine.is_shared_cpu != Some(true)).ok_or_else(|| unpriced("the billed share of its vCPUs, extended memory or local SSD is not reported"))?;
    let Catalog(skus) = client.cached(async || Skus { client: client.clone() }.list(COMPUTE_ENGINE, None, CURRENCY).await.map(|skus| Catalog(skus.into()))).await?;
    let offered = skus.iter().filter(|sku| sku.usage.as_deref() == Some("OnDemand") && sku.regions.iter().any(|id| id == region));
    let rate = |unit: &str, billed: &dyn Fn(&str) -> Option<usize>| {
        let (_, sku, subject) = offered
            .clone()
            .filter_map(|sku| sku.description.split_once(" running").map(|(subject, _)| (sku, subject)))
            .filter_map(|(sku, subject)| Some((billed(subject)?, sku, subject)))
            .max_by_key(|(length, ..)| *length)?;
        let amount = sku.prices.last().filter(|price| price.unit == unit)?.tiers.last()?.unit_price;
        Some((subject, amount))
    };
    let (series, compact) = (name.split('-').next().unwrap_or_default(), name.replace('-', ""));
    let of_series = |kind: &'static str| {
        let (compact, custom) = (compact.as_str(), name.contains("custom-"));
        move |subject: &str| {
            let words = subject.to_ascii_lowercase();
            let words = words.strip_suffix(kind)?.split_whitespace().collect::<Vec<_>>();
            let family = words.first()?.replace('-', "");
            (family.starts_with(series) && (family == series || compact.starts_with(&family)) && words.contains(&"custom") == custom && !words.iter().any(|word| matches!(*word, "sole" | "extended")))
                .then_some(family.len())
        }
    };
    let model = |text: &str| text.to_ascii_lowercase().split(['-', ' ']).filter(|word| !matches!(*word, "tesla" | "gpu" | "")).map(str::to_owned).collect::<BTreeSet<_>>();
    let memory = hardware.memory_bytes.map(|bytes| Decimal::from(bytes) / Decimal::from(GIB));
    let accelerators = machine.accelerators.iter().map(|unit| {
        let wanted = model(unit.guest_accelerator_type.as_deref()?);
        Some((unit.guest_accelerator_count?.into(), rate("h", &|subject| (subject.ends_with(" GPU") && model(subject) == wanted).then_some(0))?))
    });
    let rates = rate("h", &of_series(" instance core")).zip(rate("GiBy.h", &of_series(" instance ram")));
    let rates = rates.filter(|((core, _), (ram, _))| core.strip_suffix("Core") == ram.strip_suffix("Ram"));
    let parts = [hardware.vcpus.map(Decimal::from).zip(rates.map(|(core, _)| core)), memory.zip(rates.map(|(_, ram)| ram))];
    let parts = parts.into_iter().chain(accelerators).collect::<Option<Vec<_>>>().ok_or_else(|| unpriced("the Cloud Billing catalog names no on-demand rate for one of its parts"))?;
    let product = format!("{name} ({}, {region})", parts.iter().map(|(_, (subject, _))| subject).format(", "));
    Ok(Price::public(product, CURRENCY.to_owned(), parts.iter().map(|(count, (_, amount)): &(Decimal, _)| *count * *amount).sum(), Charge::Usage, Period::Hour))
}

pub(crate) async fn machine_type(client: &Client, zone: &Zone, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let types = client.open(async |credentials| MachineTypes::builder().with_credentials(credentials).build().await).await?;
    optional(types.get().set_project(&zone.project).set_zone(&zone.name).set_machine_type(name).send().await, "read the Compute Engine machine type")
}

pub(crate) fn custom_machine_type(name: &str) -> Option<MachineType> {
    let (family, shape) = name.split_once("custom-")?;
    (family.is_empty() || family.strip_suffix('-').is_some_and(|prefix| !prefix.is_empty() && prefix.bytes().all(|byte| byte.is_ascii_alphanumeric()))).then_some(())?;
    let shape = shape.strip_suffix("-ext").unwrap_or(shape);
    let (cpus, memory) = shape.split_once('-')?;
    let parse = |digits: &str| (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then(|| digits.parse::<i32>().ok()).flatten();
    let (cpus, memory) = (parse(cpus)?, parse(memory)?);
    (cpus > 0 && memory > 0).then(|| MachineType::new().set_name(name).set_guest_cpus(cpus).set_memory_mb(memory))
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
