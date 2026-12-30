use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{errors::grouped, names::Name};
use zirbana_costs::rates::Rate;
use zirbana_postgres::installation::Installation;
use zirbana_reachability::networks::{Attachment, Host, Links, Topology};

use crate::candidates::Assignment;
use crate::catalog::ServiceEngine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub hosts: Vec<Host<Address>>,
    pub running: BTreeMap<Address, BTreeMap<Name, usize>>,
    pub clustered: BTreeMap<Address, (Id<{ Kind::Cluster }>, usize)>,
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
    pub(super) fn availability(&self, machine: &Id<{ Kind::Machine }>) -> Availability { self.machines.get(machine.name()).map_or_default(|limits| limits.availability) }

    pub(super) fn copies(&self, workload: &Address, machine: &Id<{ Kind::Machine }>) -> usize { self.running.get(workload).and_then(|hosts| hosts.get(machine.name())).copied().unwrap_or_default() }

    pub(super) fn desired(&self, workload: &Address) -> Option<usize> { self.assigned.get(workload).map(Assignment::copies).or_else(|| self.desired.get(workload).copied()) }

    pub(super) fn served<'on>(&self, assignment: &'on Assignment) -> impl Iterator<Item = &'on Id<{ Kind::Machine }>> {
        assignment.hosts().filter(move |machine| assignment.on(machine).is_some() || self.availability(machine).is_in_service())
    }

    pub(super) fn links(&self, is_usable: impl Fn(&Attachment) -> bool) -> Links<Address> {
        let is_reached = |host: &&Host<Address>| host.id.root().try_as_machine_ref().and_then(|name| self.machines.get(name)).is_none_or(|limits| limits.availability.is_usable());
        let hosts = self.hosts.iter().filter(is_reached);
        let hosts = hosts.map(|host| Host { interfaces: host.interfaces.iter().filter(|interface| is_usable(&interface.attachment)).cloned().collect(), ..host.clone() });
        Topology::new(hosts).links()
    }

    pub(crate) fn lists(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(machine)] => self.machines.get(machine).is_none_or(|limits| limits.availability.is_present()),
            _ => self.present.contains(address) || self.runs(address),
        }
    }

    pub(super) fn runs(&self, workload: &Address) -> bool {
        let is_running = |copies: &usize| *copies > 0;
        self.running.get(workload).is_some_and(|hosts| hosts.values().any(is_running)) || self.clustered.get(workload).is_some_and(|(_, copies)| is_running(copies))
    }

    #[must_use]
    pub fn assignments(&self) -> BTreeMap<Address, Assignment> {
        let on_machines = self.locations().into_iter().map(|(workload, hosts)| (workload, Assignment::Machines(hosts)));
        let in_clusters = self.clustered.iter().map(|(workload, (cluster, copies))| (workload.clone(), Assignment::Cluster { cluster: cluster.clone(), copies: *copies }));
        on_machines.chain(in_clusters).collect()
    }

    pub(super) fn locations(&self) -> BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>> {
        let stored = self.retained.iter().flat_map(|(workload, machines)| machines.iter().map(move |machine| (workload, machine, 1)));
        let running = self.running.iter().filter(|(workload, _)| !self.retained.contains_key(*workload));
        let running = running.flat_map(|(workload, hosts)| hosts.iter().map(move |(machine, &copies)| (workload, machine, copies)));
        let hosts = stored.chain(running).filter(|(.., copies)| *copies > 0);
        grouped(hosts.filter_map(|(workload, machine, copies)| Some((workload.clone(), [(Id::try_from(machine.clone()).ok()?, copies)]))))
    }

    pub(super) fn refreshed(&self, current: &Self) -> Self {
        let is_unread = |machine: &Name| current.machines.get(machine).is_none_or(|limits| !limits.availability.is_usable());
        let is_lasting = |workload: &Address| !matches!(workload.kind(), Kind::Process | Kind::Container) && !current.running.contains_key(workload);
        let running = per_machine(&self.running).filter(|(workload, machine, _)| is_lasting(workload) || is_unread(machine)).chain(per_machine(&current.running));
        let compute = per_machine(&self.compute).filter(|(_, machine, _)| is_unread(machine)).chain(per_machine(&current.compute));
        Self {
            machines: current.machines.clone(),
            hosts: current.hosts.clone(),
            running: grouped(running.map(|(workload, machine, copies)| (workload, [(machine, copies)]))),
            clustered: self.clustered.iter().chain(&current.clustered).map(|(workload, held)| (workload.clone(), held.clone())).collect(),
            compute: grouped(compute.map(|(workload, machine, limits)| (workload, [(machine, limits)]))),
            assigned: self.assigned.iter().chain(&current.assigned).map(|(workload, assigned)| (workload.clone(), assigned.clone())).collect(),
            retained: self.retained.iter().chain(&current.retained).map(|(workload, machines)| (workload.clone(), machines.clone())).collect(),
            servers: self.servers.iter().chain(&current.servers).map(|(server, &engine)| (server.clone(), engine)).collect(),
            connections: self.connections.iter().chain(&current.connections).map(|(database, &copies)| (database.clone(), copies)).collect(),
            quotas: current.quotas.clone(),
            ..self.clone()
        }
    }

    pub(super) fn settled(self) -> Self {
        let assigned = self.assigned.iter().flat_map(|(workload, on)| on.machines().map(move |(machine, copies)| (workload.clone(), machine.name().clone(), copies.get())));
        let copies = per_machine(&self.running).chain(assigned).map(|(workload, machine, copies)| ((workload, machine), copies)).into_grouping_map().max();
        let running = grouped(copies.into_iter().map(|((workload, machine), copies)| (workload, [(machine, copies)])));
        let entering = self.assigned.iter().filter_map(|(workload, on)| {
            let Assignment::Cluster { cluster, copies } = on else { return None };
            let present = self.clustered.get(workload).map_or(0, |(_, copies)| *copies);
            Some((workload.clone(), (cluster.clone(), present.max(*copies))))
        });
        let clustered = self.clustered.iter().map(|(workload, held)| (workload.clone(), held.clone())).chain(entering).collect();
        Self { running, clustered, assigned: BTreeMap::new(), ..self }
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
    pub(super) fn service_capacity(&self) -> Option<Size> { self.memory_bytes?.checked_sub(self.reserved_bytes).and_then(NonZero::new).map(Size) }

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
    #[must_use]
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

fn per_machine<T: Copy>(workloads: &BTreeMap<Address, BTreeMap<Name, T>>) -> impl Iterator<Item = (Address, Name, T)> {
    workloads.iter().flat_map(|(workload, hosts)| hosts.iter().map(move |(machine, &value)| (workload.clone(), machine.clone(), value)))
}
