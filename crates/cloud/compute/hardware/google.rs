use google_cloud_compute_v1::client::MachineTypes;
use google_cloud_compute_v1::model::{MachineType, machine_type::Architecture};
use zirbana_accounts::ProviderError;
use zirbana_accounts::google::{PROVIDER, Project, optional};

use super::{Hardware, architecture, unlisted};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const STANDARD_DISK: &str = "pd-standard";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MACHINES]

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<MachineType, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        let listed = types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await;
        optional(listed, "read the Compute Engine machine type")?.ok_or_else(|| unlisted(PROVIDER, name))
    };
    project.client.cache.get(&format!("{}/{zone}/{name}", project.id), read).await
}

pub(crate) fn hardware(machine: &MachineType) -> Hardware {
    let cards = machine.accelerators.iter().map(|unit| (unit.guest_accelerator_type.as_deref(), unit.guest_accelerator_count));
    Hardware {
        gpus: gpus(cards).filter(|_| !shares_card(machine)),
        architectures: machine.architecture.iter().filter(|arch| **arch != Architecture::Unspecified).filter_map(Architecture::name).map(architecture).collect(),
        ..Hardware::sized(machine.guest_cpus, machine.memory_mb)
    }
}

pub(crate) fn gpus<'card>(cards: impl IntoIterator<Item = (Option<&'card str>, Option<i32>)>) -> Option<u32> {
    let mut cards = cards.into_iter().filter(|(kind, _)| kind.is_none_or(|kind| kind.starts_with("nvidia-")));
    cards.try_fold(0, |total: u32, (_, count)| total.checked_add(count?.try_into().ok()?))
}

pub(crate) fn shares_card(machine: &MachineType) -> bool { machine.name.as_deref().is_some_and(|name| name.starts_with("g4-")) && machine.guest_cpus.is_some_and(|cpus| cpus < 48) }
pub(crate) fn chips(name: &str) -> Option<u32> { name.split('-').find_map(|word| word.strip_suffix('t')?.parse().ok()) }
pub(crate) fn series(name: &str) -> String { name.split('-').next().unwrap_or_default().to_ascii_uppercase() }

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

// --- [DISKS]

pub(crate) fn boot_disk_kind(size: &str) -> &'static str {
    let series = series(size);
    match (series.as_str(), series.chars().find_map(|letter| letter.to_digit(10))) {
        ("C3" | "C3D" | "M3", _) => "pd-balanced",
        (_, None | Some(0..=2)) => STANDARD_DISK,
        (_, Some(_)) => "hyperdisk-balanced",
    }
}
