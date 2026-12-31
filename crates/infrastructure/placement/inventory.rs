use core::net::{IpAddr, SocketAddr};
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::{errors::grouped, names::Name};
use zirbana_costs::rates::Rate;
use zirbana_postgres::installation::Installation;
use zirbana_reachability::networks::{Attachment, Host, Topology};

use crate::candidates::Assignment;
use crate::catalog::ServiceEngine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub hosts: Vec<Host<Address>>,
    pub running: BTreeMap<Address, Assignment>,
    pub compute: BTreeMap<Address, BTreeMap<Name, Compute>>,
    pub desired: BTreeMap<Address, usize>,
    pub assigned: BTreeMap<Address, Assignment>,
    pub present: BTreeSet<Address>,
    pub retained: BTreeMap<Address, BTreeSet<Name>>,
    pub servers: BTreeMap<Address, (ServiceKind, ServiceEngine)>,
    pub messages: BTreeMap<Address, BTreeSet<String>>,
    pub installed: BTreeMap<Name, Installation>,
    pub connections: BTreeMap<Address, usize>,
    pub quotas: Vec<Quota>,
}

impl Evidence {
    pub(super) fn limits(&self, target: &ComputeTarget) -> Option<&Limits> { self.machines.get(target.try_as_machine_ref()?.name()) }

    pub(super) fn availability(&self, target: &ComputeTarget) -> Availability {
        match target {
            ComputeTarget::Machine(machine) => self.machines.get(machine.name()).map_or_default(|limits| limits.availability),
            ComputeTarget::Cluster(_) => Availability::Active,
        }
    }

    pub(super) fn copies(&self, workload: &Address, target: &ComputeTarget) -> usize { self.running.get(workload).and_then(|on| on.on(target)).map_or(0, NonZero::get) }

    pub(super) fn desired(&self, workload: &Address) -> Option<usize> { self.assigned.get(workload).map(Assignment::copies).or_else(|| self.desired.get(workload).copied()) }

    pub(super) fn joined(&self, is_usable: impl Fn(&Attachment) -> bool) -> BTreeSet<(Address, Address)> {
        let is_reached = |host: &&Host<Address>| host.id.root().try_as_machine_ref().and_then(|name| self.machines.get(name)).is_none_or(|limits| limits.availability.is_usable());
        let hosts = self.hosts.iter().filter(is_reached);
        let hosts = hosts.map(|host| Host { interfaces: host.interfaces.iter().filter(|interface| is_usable(&interface.attachment)).cloned().collect(), ..host.clone() });
        Topology::new(hosts).joined()
    }

    pub(crate) fn lists(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(machine)] => self.machines.get(machine).is_none_or(|limits| limits.availability.is_present()),
            _ => self.present.contains(address) || self.runs(address),
        }
    }

    pub(super) fn runs(&self, workload: &Address) -> bool { self.running.get(workload).is_some_and(|on| on.copies() > 0) }

    pub fn assignments(&self) -> BTreeMap<Address, Assignment> {
        let stored = self.retained.iter().flat_map(|(workload, machines)| machines.iter().filter_map(move |machine| Some((workload, Id::<{ Kind::Machine }>::try_from(machine.clone()).ok()?))));
        let stored = stored.map(|(workload, machine)| (workload.clone(), [(ComputeTarget::from(machine), 1)]));
        let running = places(&self.running).filter(|(workload, _, copies)| *copies > 0 && !self.retained.contains_key(workload));
        grouped(stored.chain(running.map(|(workload, target, copies)| (workload, [(target, copies)]))))
    }

    pub(super) fn refreshed(&self, current: &Self) -> Self {
        let is_unread = |machine: &Name| current.machines.get(machine).is_none_or(|limits| !limits.availability.is_usable());
        let is_unseen = |target: &ComputeTarget| target.try_as_machine_ref().is_none_or(|machine| is_unread(machine.name()));
        let running = iter::chain(self.running.keys(), current.running.keys()).unique().filter_map(|workload| {
            let seen = current.running.get(workload);
            let is_lasting = seen.is_none() && !matches!(workload.kind(), Kind::Process | Kind::Container);
            let planned = self.running.get(workload).into_iter().flat_map(|on| &on.0).filter(|(target, _)| is_lasting || is_unseen(target));
            let on = seen.cloned().unwrap_or_default().or(planned.map(|(target, &copies)| (target.clone(), copies)).collect());
            (!on.0.is_empty()).then(|| (workload.clone(), on))
        });
        let compute = self.compute.iter().map(|(workload, held)| (workload, held.iter().filter(|(machine, _)| is_unread(machine)).collect_vec()));
        let compute = compute.chain(current.compute.iter().map(|(workload, held)| (workload, held.iter().collect_vec())));
        Self {
            machines: current.machines.clone(),
            hosts: current.hosts.clone(),
            running: running.collect(),
            compute: grouped(compute.map(|(workload, held)| (workload.clone(), held.into_iter().map(|(machine, &limits)| (machine.clone(), limits))))),
            assigned: self.assigned.iter().chain(&current.assigned).map(|(workload, assigned)| (workload.clone(), assigned.clone())).collect(),
            retained: self.retained.iter().chain(&current.retained).map(|(workload, machines)| (workload.clone(), machines.clone())).collect(),
            servers: self.servers.iter().chain(&current.servers).map(|(server, &engine)| (server.clone(), engine)).collect(),
            connections: self.connections.iter().chain(&current.connections).map(|(database, &copies)| (database.clone(), copies)).collect(),
            quotas: current.quotas.clone(),
            ..self.clone()
        }
    }

    pub(super) fn settled(self) -> Self {
        let copies = places(&self.running).chain(places(&self.assigned)).map(|(workload, target, copies)| ((workload, target), copies)).into_grouping_map().max();
        let running = grouped(copies.into_iter().map(|((workload, target), copies)| (workload, [(target, copies)])));
        Self { running, assigned: BTreeMap::new(), ..self }
    }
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
    pub cost: Option<Rate>,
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

    pub(super) fn total(parts: &(impl Iterator<Item = (Self, usize)> + Clone)) -> Self {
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

// --- [QUOTAS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub orders: BTreeMap<Address, u64>,
    pub reservations: Vec<Reservation> = Vec::new(),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub orders: BTreeSet<Address>,
    pub available: u64,
    pub units: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn places(workloads: &BTreeMap<Address, Assignment>) -> impl Iterator<Item = (Address, ComputeTarget, usize)> {
    workloads.iter().flat_map(|(workload, on)| on.0.iter().map(move |(target, &copies)| (workload.clone(), target.clone(), copies)))
}
