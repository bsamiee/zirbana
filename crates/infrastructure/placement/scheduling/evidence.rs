use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ProcessReference};

use crate::errors::PlacementConflict;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub retained: BTreeMap<Name, Name>,
    pub disk_bytes: BTreeMap<Workload, u64>,
    pub compute: BTreeMap<Workload, Compute>,
    pub pending_disk: BTreeSet<Name>,
    pub addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub pending_network: BTreeSet<Name>,
    pub overlay_addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub running: BTreeMap<Workload, BTreeMap<Name, usize>>,
    pub allocating: BTreeSet<Name>,
    pub quotas: Vec<Quota>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub by_machine: BTreeMap<Name, u64>,
}

impl Quota {
    pub(super) fn fixed(&self, evidence: &Evidence) -> u128 { evidence.allocating.iter().filter_map(|machine| self.by_machine.get(machine)).map(|&charge| u128::from(charge)).sum() }

    pub(super) fn conflict(&self, required: u128) -> Option<PlacementConflict> {
        (required > u128::from(self.remaining)).then(|| PlacementConflict::Quota { scope: self.scope.clone(), name: self.name.clone(), required, remaining: self.remaining })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    pub available: bool,
    pub cpus: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub gpus: Option<u32>,
    pub disk_bytes: Option<u64>,
    pub incompatible: BTreeSet<Workload>,
    pub failure_domain: Option<FailureDomain>,
    pub cost: Option<Price>,
}

impl Limits {
    pub(super) fn capacity(&self, resource: Resource) -> Option<u64> {
        match resource {
            Resource::Cpu => self.cpus.map(u64::from),
            Resource::Memory => self.memory_bytes,
            Resource::Gpu => self.gpus.map(u64::from),
            Resource::Disk => self.disk_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub currency: String,
    pub per_second: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FailureDomain {
    pub provider: String,
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Workload {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("{_0}")]
    Container(Id<{ Kind::Container }>),
    #[display("{_0}")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("instance:{_0}")]
    Instance(Name),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Resource {
    #[display("CPUs")]
    Cpu,
    #[display("memory")]
    Memory,
    #[display("GPUs")]
    Gpu,
    #[display("disk")]
    Disk,
}

impl Resource {
    pub(super) fn requested(pending_disk: bool) -> impl Iterator<Item = Self> { [Self::Cpu, Self::Memory, Self::Gpu].into_iter().chain((!pending_disk).then_some(Self::Disk)) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compute {
    pub cpus: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub gpus: Option<NonZero<u16>>,
}

impl Compute {
    pub(super) fn reserve(self, other: Self) -> Self {
        Self { cpus: self.cpus.max(other.cpus), memory: core::cmp::max_by_key(self.memory, other.memory, |size| size.map(|size| size.0)), gpus: self.gpus.max(other.gpus) }
    }
}
