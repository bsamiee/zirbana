use bytesize::{GIB, MIB};
use futures::future;
use google_cloud_compute_v1::client::{MachineTypes, Projects, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{MachineType, machine_type};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use zirbana_accounts::google::{Client, optional};
use zirbana_accounts::{Provider, ProviderError};

use super::{Availability, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::google::{Machines, Zone};
use crate::quotas::google::Requirement;
use crate::{quotas, reservations};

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
    let series = name.split_once('-').map_or(name, |(series, _)| series);
    let cpu = quotas::google::cpu_metric(series);
    let hardware = hardware(&found);
    let vcpus = hardware.vcpus;
    let gpus = match (found.accelerators.as_slice(), &cpu) {
        ([], Ok(None)) => None,
        _ => hardware.gpus,
    };
    let storage = found.maximum_persistent_disks_size_gb.and_then(|maximum| {
        Some(Storage::AttachmentLimit { total_bytes: u64::try_from(maximum).ok()?.checked_mul(GIB)?, devices: found.maximum_persistent_disks.and_then(|count| u32::try_from(count).ok()) })
    });
    let on_demand = match (series, gpus) {
        ("a4" | "a4x" | "a5x", _) => Some(false),
        ("a3", _) if name.starts_with("a3-ultragpu-") => Some(false),
        ("a3", gpus) if name.starts_with("a3-highgpu-") => gpus.filter(|count| *count > 0).map(|count| count == 8),
        (_, Some(1..)) if cpu.is_err() => None,
        _ => Some(true),
    };
    let state = found.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref());
    let availability = match (zone.as_ref().ok().and_then(|zone| zone.status.as_ref()), state, on_demand, custom) {
        (_, _, Some(false), _) | (Some(Status::Down), _, _, _) | (_, Some(State::Obsolete | State::Deleted), _, _) => Availability::Unavailable,
        (Some(Status::Up), None | Some(State::Active | State::Deprecated), Some(true), false) => Availability::Offered,
        _ => Availability::Unknown,
    };
    let account = project.as_ref().ok().and_then(|project| project.name.as_deref()).filter(|account| !account.is_empty());
    let required = Requirement { series, machine_type: name, vcpus, gpus };
    let limits = project.as_ref().ok().zip(account).filter(|_| availability != Availability::Unavailable);
    let global = limits.map_or_default(|(held, confirmed)| quotas::google::global(held, confirmed, &required, &cpu));
    let (regional, reservations) = match (availability, account) {
        (Availability::Unavailable, _) => (Ok(Vec::new()), Ok(Vec::new())),
        (_, Some(confirmed)) => {
            let place = Zone { project: confirmed.to_owned(), name: machines.zone.name.clone() };
            let regional = quotas::google::regional(client, confirmed, region, &required, cpu, at);
            future::join(regional, reservations::google::read(client, &place, name, &found.accelerators, at)).await
        }
        (_, None) => (Err(ProviderError::sdk(provider, "identify the Compute Engine quota project")("the provider did not confirm the canonical project ID")), Ok(Vec::new())),
    };
    let (quotas, failures): (Vec<_>, Vec<_>) = global.into_iter().chain(regional.unwrap_or_else(|error| vec![Err(error)])).partition_result();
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
        .chain(match on_demand {
            Some(false) => Some(format!("{name} does not support standard on-demand provisioning")),
            None => Some(format!("The published machine family and observed GPU count did not establish {name}'s on-demand eligibility")),
            Some(true) => None,
        })
        .collect();
    Ok(Offer {
        hardware: Hardware { gpus, ..hardware },
        quotas,
        reservations: reservations.unwrap_or_default(),
        storage,
        locations: [Location { kind, id, availability }].into(),
        warnings,
        price_warnings: vec!["Compute Engine's machine type does not identify Cloud Billing SKUs for this configuration".to_owned()],
        ..Offer::new(provider, name.to_owned())
    })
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
