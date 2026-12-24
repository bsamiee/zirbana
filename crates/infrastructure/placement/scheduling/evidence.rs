use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_postgres::installation::Installation;

use crate::errors::PlacementConflict;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub running: BTreeMap<Address, BTreeMap<Name, usize>>,
    pub present: BTreeSet<Address>,
    pub retained: BTreeMap<Name, Name>,
    pub installed: BTreeMap<Name, Installation>,
    pub compute: BTreeMap<Address, Compute>,
    pub pending_disk: BTreeSet<Name>,
    pub addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub pending_network: BTreeSet<Name>,
    pub overlay_addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub allocating: BTreeSet<Name>,
    pub quotas: Vec<Quota>,
}

impl Evidence {
    pub(crate) fn lists(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(machine)] => !self.allocating.contains(machine),
            _ => self.present.contains(address) || self.running.get(address).is_some_and(|hosts| hosts.values().any(|&copies| copies > 0)),
        }
    }

    pub(super) fn hosts(&self) -> BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>> {
        let stored = self.retained.iter().map(|(instance, machine)| (Address::from(Segment::Instance(instance.clone())), (machine, 1)));
        let running = self.running.iter().filter(|(workload, _)| !matches!(workload.segments(), [Segment::Instance(name)] if self.retained.contains_key(name)));
        let running = running.flat_map(|(workload, hosts)| hosts.iter().map(move |(machine, &copies)| (workload.clone(), (machine, copies))));
        grouped(stored.chain(running).filter(|(_, (_, copies))| *copies > 0).filter_map(|(workload, (machine, copies))| Some((workload, [(Id::try_from(machine.clone()).ok()?, copies)]))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub by_machine: BTreeMap<Name, u64>,
}

impl Quota {
    pub(super) fn required<'machine>(&self, evidence: &'machine Evidence, used: impl IntoIterator<Item = &'machine Name>) -> u128 {
        let machines = used.into_iter().filter(|machine| !evidence.allocating.contains(*machine)).chain(&evidence.allocating);
        machines.filter_map(|machine| self.by_machine.get(machine)).map(|&charge| u128::from(charge)).fold(0, u128::saturating_add)
    }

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
    pub incompatible: BTreeSet<Address>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, strum::VariantArray)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compute {
    pub cpus: Option<NonZero<u16>> = None,
    pub memory: Option<Size> = None,
    pub gpus: Option<NonZero<u16>> = None,
    pub disk_bytes: u64 = 0,
}

impl Compute {
    pub(super) fn reserve(self, other: Self) -> Self {
        Self {
            cpus: self.cpus.max(other.cpus),
            memory: core::cmp::max_by_key(self.memory, other.memory, |size| size.map(|size| size.0)),
            gpus: self.gpus.max(other.gpus),
            disk_bytes: self.disk_bytes.max(other.disk_bytes),
        }
    }

    pub(super) fn amount(self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.cpus.map_or(0, |count| count.get().into()),
            Resource::Memory => self.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.gpus.map_or(0, |count| count.get().into()),
            Resource::Disk => self.disk_bytes,
        }
    }
}
