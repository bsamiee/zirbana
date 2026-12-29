use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::Serialize;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{
    errors::grouped,
    hosting::ServiceKind,
    names::Name,
    quantities::{Cpus, Size},
};
use zirbana_postgres::installation::Installation;

use crate::{catalog::ServiceEngine, errors::PlacementConflict};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub running: BTreeMap<Address, BTreeMap<Name, usize>>,
    pub reviewed: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>,
    pub released: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>,
    pub present: BTreeSet<Address>,
    pub retained: BTreeMap<Address, Name>,
    pub servers: BTreeMap<Address, (ServiceKind, ServiceEngine)>,
    pub messages: BTreeMap<Address, BTreeSet<String>>,
    pub installed: BTreeMap<Name, Installation>,
    pub compute: BTreeMap<Address, BTreeMap<Name, Compute>>,
    pub addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub overlay_addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub allocating: BTreeSet<Name>,
    pub quotas: Vec<Quota>,
}

impl Evidence {
    pub(crate) fn is_available(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.machines.get(machine.name()).is_some_and(|limits| limits.available) }

    pub(crate) fn lists(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(machine)] => !self.allocating.contains(machine),
            _ => self.present.contains(address) || self.runs(address),
        }
    }

    pub(super) fn runs(&self, workload: &Address) -> bool { self.running.get(workload).is_some_and(|hosts| hosts.values().any(|&copies| copies > 0)) }

    pub(super) fn reviews(&self, unit: &Address) -> bool { self.reviewed.keys().any(|workload| unit.contains(workload)) }

    #[must_use]
    pub fn hosts(&self) -> BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>> {
        let stored = self.retained.iter().map(|(instance, machine)| (instance.clone(), (machine, 1)));
        let running = self.running.iter().filter(|(workload, _)| !self.retained.contains_key(*workload));
        let running = running.flat_map(|(workload, hosts)| hosts.iter().map(move |(machine, &copies)| (workload.clone(), (machine, copies))));
        grouped(stored.chain(running).filter(|(_, (_, copies))| *copies > 0).filter_map(|(workload, (machine, copies))| Some((workload, [(Id::try_from(machine.clone()).ok()?, copies)]))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub orders: BTreeMap<Address, u64>,
}

impl Quota {
    pub(super) fn required<'machine>(&self, evidence: &'machine Evidence, used: impl IntoIterator<Item = &'machine Name>) -> u128 {
        let used = used.into_iter().chain(&evidence.allocating).collect::<BTreeSet<_>>();
        let is_ordered = |order: &Address| match order.segments() {
            [Segment::Machine(machine)] => used.contains(machine),
            _ => true,
        };
        self.orders.iter().filter(|(order, _)| is_ordered(order)).map(|(_, &required)| u128::from(required)).sum()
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
    pub reserved_bytes: u64,
    pub unreserved_bytes: u64,
    pub gpus: Option<u32>,
    pub disk_bytes: Option<u64>,
    pub listeners: BTreeSet<SocketAddr>,
    pub incompatible: BTreeSet<Address>,
    pub failure_domain: Option<FailureDomain>,
    pub cost: Option<Price>,
}

impl Limits {
    #[must_use]
    pub fn service_capacity(&self) -> Option<Size> { self.memory_bytes?.checked_sub(self.reserved_bytes).and_then(NonZero::new).map(Size) }

    #[must_use]
    pub const fn occupied_bytes(&self) -> u64 { self.reserved_bytes.saturating_add(self.unreserved_bytes) }

    pub(super) fn capacity(&self, resource: Resource) -> Option<u64> {
        match resource {
            Resource::Cpu => self.cpus.map(|count| u64::from(count) * 1000),
            Resource::Memory => self.memory_bytes.map(|bytes| bytes.saturating_sub(self.occupied_bytes())),
            Resource::Gpu => self.gpus.map(u64::from),
            Resource::Disk => self.disk_bytes,
        }
    }

    pub(super) fn is_taken(&self, port: NonZero<u16>, blocks: impl Fn(IpAddr) -> bool) -> bool { self.listeners.iter().any(|listener| listener.port() == port.get() && blocks(listener.ip())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Price {
    pub currency: String,
    #[schemars(with = "String")]
    pub per_second: Decimal,
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hourly = self.per_second.saturating_mul(Duration::from_hours(1).as_secs().into());
        write!(f, "{} {} an hour", hourly.round_sf(3).unwrap_or(hourly).normalize(), self.currency)
    }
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
    pub cpus: Option<Cpus> = None,
    pub memory: Option<Size> = None,
    pub gpus: Option<NonZero<u16>> = None,
    pub disk_bytes: u64 = 0,
}

impl Compute {
    #[must_use]
    pub fn reserve(self, other: Self) -> Self {
        Self { cpus: self.cpus.max(other.cpus), memory: self.memory.max(other.memory), gpus: self.gpus.max(other.gpus), disk_bytes: self.disk_bytes.max(other.disk_bytes) }
    }

    pub(super) fn amount(self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.cpus.map_or(0, |count| count.thousandths().get().into()),
            Resource::Memory => self.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.gpus.map_or(0, |count| count.get().into()),
            Resource::Disk => self.disk_bytes,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn incomparable<'prices, Machine>(prices: &'prices BTreeMap<Machine, Option<&'prices Price>>) -> Option<(&'prices Machine, Option<&'prices Price>)> {
    let first = prices.values().find_map(|price| *price);
    let differs = |price: &Price| price.per_second < Decimal::ZERO || price.currency.trim().is_empty() || first.is_some_and(|first| !first.currency.eq_ignore_ascii_case(&price.currency));
    prices.iter().map(|(machine, price)| (machine, *price)).find(|(_, price)| price.is_none_or(differs))
}
