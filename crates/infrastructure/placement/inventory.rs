use core::net::{IpAddr, SocketAddr};
use core::{mem::take, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_costs::quotas::QuotaDemand;
use zirbana_costs::rates::Cost;
use zirbana_postgres::installation::Installation;
use zirbana_reachability::networks::{Attachment, Host, Topology};

use crate::candidates::Assignment;
use crate::catalog::ServiceEngine;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVIDENCE]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Id<{ Kind::Machine }>, Limits>,
    pub hosts: Vec<Host<Address>>,
    pub workloads: BTreeMap<Address, Workload>,
    pub quotas: Vec<QuotaDemand<Address>>,
}

impl Evidence {
    pub fn refreshed(self, later: Self, lists: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Self {
        let Self { machines, hosts, workloads: seen, quotas } = later;
        let standing = self.workloads.into_iter().map(|(address, known)| {
            let later = seen.get(&address).unwrap_or(const { &Workload { .. } });
            let is_listed = later.running.is_some() || matches!(address.kind(), Kind::Process | Kind::Container);
            let is_replaced = |target: &ComputeTarget| later.running.as_ref().is_some_and(|on| on.0.contains_key(target)) || is_listed && target.try_as_machine_ref().is_some_and(&lists);
            let stored = if later.stored.is_empty() { known.stored } else { BTreeSet::new() };
            (address, Workload { stored, ..known }.standing(|target| !is_replaced(target)))
        });
        let mut evidence = Self { machines, hosts, workloads: standing.collect(), quotas };
        evidence.extend(seen);
        evidence
    }

    pub(super) fn assign(&mut self, assigned: BTreeMap<Address, Assignment>) {
        self.workloads.values_mut().for_each(|known| known.assigned = None);
        self.extend(assigned.into_iter().map(|(workload, on)| (workload, Workload { assigned: Some(on), .. })));
    }

    pub(super) fn settled(mut self) -> Self {
        for known in self.workloads.values_mut() {
            let copies = known.running.iter().chain(&known.assigned).flat_map(|on| &on.0).into_grouping_map().max();
            let on = copies.into_iter().map(|(target, &copies)| (target.clone(), copies)).collect::<Assignment>();
            (known.running, known.assigned) = (Some(on).filter(|on| !on.0.is_empty()), None);
        }
        self
    }

    pub(super) fn workload(&self, address: &Address) -> &Workload { self.workloads.get(address).unwrap_or(const { &Workload { .. } }) }

    pub(super) fn limits(&self, target: &ComputeTarget) -> Option<&Limits> { self.machines.get(target.try_as_machine_ref()?) }

    pub(super) fn availability(&self, target: &ComputeTarget) -> Availability {
        match target {
            ComputeTarget::Machine(machine) => self.machines.get(machine).map_or_default(|limits| limits.availability),
            ComputeTarget::Cluster(_) => Availability::Active,
        }
    }

    pub(super) fn joined(&self, is_usable: impl Fn(&Attachment) -> bool) -> BTreeSet<(Address, Address)> {
        let is_reached = |host: &&Host<Address>| host.id.root().try_as_machine_ref().and_then(|name| self.machines.get(name)).is_none_or(|limits| limits.availability.is_usable());
        let hosts = self.hosts.iter().filter(is_reached);
        let hosts = hosts.map(|host| Host { interfaces: host.interfaces.iter().filter(|interface| is_usable(&interface.attachment)).cloned().collect(), ..host.clone() });
        Topology::new(hosts).joined()
    }

    pub(crate) fn lists(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(machine)] => self.machines.get(machine).is_none_or(|limits| limits.availability.is_present()),
            _ => self.workload(address).running.as_ref().is_some_and(|on| on.0.is_empty() || on.copies() > 0),
        }
    }
}

impl Extend<(Address, Workload)> for Evidence {
    fn extend<Seen: IntoIterator<Item = (Address, Workload)>>(&mut self, seen: Seen) {
        for (address, seen) in seen {
            let known = self.workloads.entry(address).or_default();
            *known = take(known).and(seen);
        }
    }
}

impl FromIterator<(Address, Workload)> for Evidence {
    fn from_iter<Seen: IntoIterator<Item = (Address, Workload)>>(seen: Seen) -> Self {
        let mut evidence = Self::default();
        evidence.extend(seen);
        evidence
    }
}

// --- [WORKLOADS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workload {
    pub running: Option<Assignment> = None,
    pub compute: BTreeMap<ComputeTarget, Compute> = BTreeMap::new(),
    pub stored: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
    pub desired: Option<usize> = None,
    pub assigned: Option<Assignment> = None,
    pub server: Option<Server> = None,
    pub messages: Option<BTreeSet<String>> = None,
    pub connections: Option<usize> = None,
}

impl Workload {
    pub fn copy(on: impl Into<ComputeTarget>, compute: Compute) -> Self {
        let on = on.into();
        Self { running: Some(Assignment::from_iter([(on.clone(), 1)])), compute: BTreeMap::from([(on, compute)]), .. }
    }

    pub fn and(self, later: Self) -> Self {
        let compute = self.compute.into_iter().chain(later.compute).into_grouping_map().reduce(|most, _, next| most.reserve(next));
        Self {
            running: [self.running, later.running].into_iter().flatten().reduce(|one, other| one.0.into_iter().chain(other.0).collect()),
            compute: compute.into_iter().collect(),
            stored: &self.stored | &later.stored,
            desired: later.desired.or(self.desired),
            assigned: later.assigned.or(self.assigned),
            server: later.server.or(self.server),
            messages: later.messages.or(self.messages),
            connections: later.connections.or(self.connections),
        }
    }

    pub fn standing(self, stands: impl Fn(&ComputeTarget) -> bool) -> Self {
        let running = self.running.filter(|on| on.0.is_empty() || on.0.keys().any(&stands));
        Self { running: running.map(|on| on.0.into_iter().filter(|(target, _)| stands(target)).collect()), compute: self.compute.into_iter().filter(|(target, _)| stands(target)).collect(), ..self }
    }

    pub(super) fn copies(&self, target: &ComputeTarget) -> usize { self.running.as_ref().and_then(|on| on.on(target)).map_or(0, NonZero::get) }

    pub(super) fn on(&self) -> Assignment {
        let running = self.running.iter().filter(|_| self.stored.is_empty()).flat_map(Assignment::running);
        self.stored.iter().map(|machine| (ComputeTarget::from(machine.clone()), 1)).chain(running.map(|(target, copies)| (target.clone(), copies.get()))).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub category: ServiceKind,
    pub engine: ServiceEngine,
    pub installation: Option<Installation>,
}

// --- [MACHINES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    pub availability: Availability,
    pub cpus: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub reserved_bytes: u64,
    pub unreserved_bytes: u64,
    pub gpus: Option<u32>,
    pub disk_bytes: Option<u64>,
    pub listeners: BTreeSet<SocketAddr>,
    pub incompatible: BTreeSet<Address>,
    pub failure_domain: Option<FailureDomain>,
    pub cost: Option<Cost>,
}

impl Limits {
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Availability {
    Absent,
    Unordered,
    Ordered,
    Lost,
    #[default]
    Unreachable,
    Cordoned,
    Retiring,
    Active,
}

impl Availability {
    const fn is_present(self) -> bool { matches!(self, Self::Lost | Self::Unreachable | Self::Cordoned | Self::Retiring | Self::Active) }

    pub(super) const fn is_billed(self) -> bool { self.is_present() || matches!(self, Self::Ordered) }

    pub(super) const fn is_usable(self) -> bool { !matches!(self, Self::Absent | Self::Lost | Self::Unreachable) }

    pub(super) const fn is_in_service(self) -> bool { self.is_present() && self.is_usable() }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum FailureDomain {
    #[display("site {_0}")]
    Site(Name),
    #[display("{location} at {provider}")]
    Supplied { provider: String, location: String },
}

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, strum::VariantArray, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ComputeResource")]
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
    pub fn reserve(self, other: Self) -> Self {
        Self { cpus: self.cpus.max(other.cpus), memory: self.memory.max(other.memory), gpus: self.gpus.max(other.gpus), disk_bytes: self.disk_bytes.max(other.disk_bytes) }
    }

    pub fn total(parts: &(impl Iterator<Item = (Self, usize)> + Clone)) -> Self {
        let sum = |resource| parts.clone().map(|(compute, copies)| compute.amount(resource).saturating_mul(copies as u64)).fold(0, u64::saturating_add);
        Self {
            cpus: Cpus::from_thousandths(u32::try_from(sum(Resource::Cpu)).unwrap_or(u32::MAX)),
            memory: NonZero::new(sum(Resource::Memory)).map(Size),
            gpus: NonZero::new(u16::try_from(sum(Resource::Gpu)).unwrap_or(u16::MAX)),
            disk_bytes: sum(Resource::Disk),
        }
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
