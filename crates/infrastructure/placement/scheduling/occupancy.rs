use core::{cmp::Reverse, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use zirbana::cluster::Cluster;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::{Site, grouped};
use zirbana::filesystem::Server;
use zirbana::machine::MachinePool;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};

use super::program::{Range, whole};
use super::workloads::{Demand, Prerequisite, Workloads};
use super::{Allocation, Reserved};
use crate::candidates::{Assignment, Located};
use crate::catalog::{ServiceEngine, interface};
use crate::dependencies::Link;
use crate::errors::UnsuitableReason;
use crate::inventory::{Availability, Compute, Evidence, Limits, Resource};
use crate::services::{Hosting, Instance, ServicePlacement, reverse_proxy};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FLEETS]

#[derive(Debug, Clone)]
pub(super) struct Fleet {
    pub environment: Environment,
    pub ports: BTreeMap<(Id<{ Kind::Machine }>, NonZero<u16>), Site>,
}

impl Fleet {
    pub(super) const fn is_distributed(&self) -> bool { self.environment.machines.len() + self.environment.clusters.len() > 1 }

    pub(super) fn pool(&self, target: &ComputeTarget) -> Option<&Id<{ Kind::MachinePool }>> { self.environment.machines.find(target.try_as_machine_ref()?)?.pool.as_ref() }

    pub(super) fn members(&self, pool: &MachinePool) -> Vec<ComputeTarget> { self.environment.pool_members(&pool.id).map(|machine| machine.id.clone().into()).collect() }

    pub(super) fn is_member(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.environment.clusters.iter().flat_map(Cluster::members).any(|member| member == machine) }

    pub(super) fn hosts<'target>(&'target self, target: &'target ComputeTarget) -> Option<Vec<&'target Id<{ Kind::Machine }>>> {
        match target {
            ComputeTarget::Machine(machine) => Some(vec![machine]),
            ComputeTarget::Cluster(cluster) => Some(self.environment.clusters.find(cluster)?.members().collect_vec()).filter(|members| !members.is_empty()),
        }
    }

    pub(super) fn filesystem_server(&self, filesystem: &Address) -> Option<Address> {
        match self.environment.filesystem_server(filesystem)? {
            Server::Machine(machine) => Some(Address::from(&machine)),
            Server::Supplier => Some(filesystem.clone()),
            Server::External(_) => None,
        }
    }
}

// --- [OCCUPANCY]

#[derive(Debug, Clone)]
pub(crate) struct Occupancy {
    pub(super) fleet: Arc<Fleet>,
    pub(super) workloads: Workloads,
    pub(super) evidence: Evidence,
    joined: BTreeSet<(Address, Address)>,
    present: BTreeMap<Address, Assignment>,
    shares: BTreeMap<(Address, ComputeTarget), Option<Size>>,
}

impl Occupancy {
    pub(super) fn new(fleet: Arc<Fleet>, workloads: Workloads, evidence: Evidence, joined: BTreeSet<(Address, Address)>) -> Self {
        let running = evidence.workloads.iter().filter(|(_, known)| known.running.as_ref().is_some_and(|on| on.copies() > 0));
        let servers = running.filter_map(|(workload, known)| known.server.as_ref().map(|server| (workload.clone(), Demand::server(server.category, server.engine, Compute { .. }))));
        let workloads = Workloads { others: servers.chain(workloads.others).collect(), ..workloads };
        let present = evidence.workloads.iter().map(|(workload, known)| (workload.clone(), known.on())).filter(|(_, on)| on.copies() > 0).collect::<BTreeMap<_, _>>();
        let proxied = present.iter().filter(|(workload, _)| workloads.others.get(*workload).is_some_and(|demand| demand.is_proxied && !workloads.requested.contains_key(*workload)));
        let fronts = proxied.flat_map(|(_, on)| on.machines()).map(|machine| (proxy(machine), machine.places())).collect_vec();
        let unshared = Self { fleet, workloads, evidence, joined, present: present.into_iter().chain(fronts).collect(), shares: BTreeMap::new() };
        Self { shares: unshared.shares(), ..unshared }
    }

    pub(super) fn with(&self, workloads: Workloads, evidence: Evidence) -> Self {
        let joined = evidence.joined(|attachment| attachment.address.is_some());
        Self::new(Arc::clone(&self.fleet), workloads, evidence, joined)
    }

    // --- [WORKLOADS]

    fn demand(&self, workload: &Address) -> &Demand { self.workloads.get(workload).unwrap_or(const { &Demand { .. } }) }

    pub(super) fn staying(&self) -> impl Iterator<Item = (&Address, &Assignment)> { self.present.iter().filter(|(workload, _)| !self.workloads.requested.contains_key(*workload)) }

    pub(super) fn listeners(&self, target: &ComputeTarget, port: NonZero<u16>) -> impl Iterator<Item = &Address> {
        self.staying().filter(move |(workload, on)| on.on(target).is_some() && self.demand(workload).ports.contains(&port)).map(|(workload, _)| workload)
    }

    pub(super) fn is_vacant(&self, target: &ComputeTarget) -> bool {
        let front = target.try_as_machine_ref().map(proxy);
        self.staying().all(|(workload, on)| on.on(target).is_none() || Some(workload) == front.as_ref())
    }

    pub(crate) fn is_clustered(&self, workload: &Address) -> bool {
        let requested = self.workloads.requested.get(workload).map(|demand| demand.targets.keys().any(|target| target.try_as_cluster_ref().is_some()));
        requested.unwrap_or_else(|| self.present.get(workload).is_some_and(|on| on.clusters().next().is_some()))
    }

    pub(super) fn movable(&self) -> impl Iterator<Item = (&Address, &Demand)> {
        let Workloads { requested, others, prerequisites, .. } = &self.workloads;
        let staying = others.iter().filter(move |(workload, _)| self.evidence.lists(workload));
        let processes = requested.iter().chain(staying).filter(|(workload, demand)| workload.kind() == Kind::Process && !demand.is_task());
        let mounts = move |workload: &Address| prerequisites.iter().any(|Prerequisite { link, .. }| link.from == *workload && link.to.kind() == Kind::Volume);
        processes.filter(move |(workload, _)| !self.is_clustered(workload) && !mounts(workload))
    }

    pub(super) fn place(&self, workload: &Address) -> Option<Assignment> {
        let is_asleep = self.workloads.others.get(workload).is_some_and(Demand::is_asleep);
        match (ComputeTarget::try_from(workload), self.present.get(workload)) {
            (Ok(target), _) => Some(iter::once((target, 1)).collect()),
            (Err(_), Some(on)) => Some(on.clone()),
            (Err(_), None) => (!is_asleep).then(Assignment::default),
        }
    }

    pub(super) fn kept(&self, pool: &MachinePool) -> impl Iterator<Item = ComputeTarget> {
        let owned = self.fleet.members(pool).into_iter().filter_map(|machine| {
            let rank = match self.evidence.availability(&machine) {
                Availability::Absent | Availability::Unordered => return None,
                Availability::Lost => 0,
                Availability::Retiring => 1,
                Availability::Unreachable => 2,
                Availability::Ordered => 3,
                Availability::Cordoned | Availability::Active => 4,
            };
            Some((Reverse((rank, self.present.values().filter(|on| on.0.contains_key(&machine)).count())), machine))
        });
        owned.sorted_by_key(|(rank, _)| *rank).take(pool.min.into()).map(|(_, machine)| machine)
    }

    pub(super) fn is_cordoned(&self, target: &ComputeTarget) -> bool {
        matches!((self.evidence.availability(target), self.fleet.pool(target)), (Availability::Cordoned, _) | (Availability::Retiring, None))
    }

    pub(super) fn range(&self, workload: &Address, demand: &Demand, target: &ComputeTarget, range: Range) -> Range {
        let stored = self.stored(workload, demand);
        let any = match target {
            ComputeTarget::Cluster(_) => demand.seated(),
            ComputeTarget::Machine(_) if demand.is_asleep() => Range::up_to(1),
            ComputeTarget::Machine(machine) => Range { least: range.least.max((stored.contains(machine) && stored.len() <= demand.copies.least as usize).into()), ..range },
        };
        let is_left_out = range.most == 0 && self.evidence.availability(target) == Availability::Lost;
        let assigned = self.evidence.workload(workload).assigned.as_ref().filter(|_| !is_left_out && !demand.is_asleep());
        assigned.map_or(any, |assigned| Range::exactly(whole(assigned.on(target).map_or(0, NonZero::get))))
    }

    fn stored(&self, workload: &Address, demand: &Demand) -> BTreeSet<&Id<{ Kind::Machine }>> {
        let is_left_out = |machine: &Id<{ Kind::Machine }>| demand.targets.get(&ComputeTarget::from(machine.clone())).is_some_and(|range| range.most == 0);
        self.evidence.workload(workload).stored.iter().filter(|machine| !is_left_out(machine)).collect()
    }

    pub(super) fn unsuitable(&self, workload: &Address, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Option<UnsuitableReason> {
        let Some(limits) = self.evidence.machines.get(machine) else { return Some(UnsuitableReason::Unobserved) };
        let unavailable = (!limits.availability.is_usable()).then_some(UnsuitableReason::Unavailable);
        let stored = Some(self.stored(workload, demand)).filter(|stored| !stored.is_empty() && !stored.contains(machine) && stored.len() >= demand.copies.most as usize);
        let used = self.workloads.uses.iter().filter(|(program, _)| program == workload).map(|(_, resource)| resource.clone());
        let unmet = || workload.ancestors().chain(used).find(|part| limits.incompatible.contains(part));
        unavailable.or_else(|| stored.map(|stored| UnsuitableReason::Stored(stored.into_iter().cloned().collect()))).or_else(|| unmet().map(UnsuitableReason::Incompatible))
    }

    // --- [PROXIES]

    pub(super) fn is_fronted(&self, target: &ComputeTarget) -> bool { target.try_as_machine_ref().is_some_and(|machine| self.present.contains_key(&proxy(machine))) }

    pub(super) fn prepared_fronts(&self) -> BTreeSet<&ComputeTarget> {
        let calling = self.movable().filter(|(_, demand)| demand.is_proxied).flat_map(|(_, demand)| demand.targets.keys()).filter(|target| target.try_as_machine_ref().is_some());
        calling.filter(|machine| self.evidence.availability(machine).is_in_service() && !self.is_fronted(machine)).collect()
    }

    // --- [CAPACITY]

    fn compute(&self, workload: &Address, target: &ComputeTarget) -> Compute {
        let (demand, observed) = (self.demand(workload), self.evidence.workload(workload).compute.get(target).copied());
        let compute = if self.workloads.requested.contains_key(workload) { demand.starting(observed) } else { demand.running(observed) };
        self.shares.get(&(workload.clone(), target.clone())).map_or(compute, |&memory| Compute { memory, ..compute })
    }

    pub(super) fn amount(&self, workload: &Address, target: &ComputeTarget, limits: &Limits, resource: Resource) -> u64 {
        limits.capacity(resource).map_or_else(|| self.demand(workload).declared, |_| self.compute(workload, target)).amount(resource)
    }

    pub(super) fn invocations(&self, workload: &Address, target: &ComputeTarget) -> usize { if self.demand(workload).is_task() { self.evidence.workload(workload).copies(target) } else { 0 } }

    pub(super) fn claims(&self, target: &ComputeTarget, limits: &Limits, resource: Resource) -> [Vec<(Address, u64)>; 2] {
        let held = self.staying().map(|(workload, on)| (workload, on.on(target).map_or(0, NonZero::get)));
        let busy = self.workloads.requested.keys().filter(|_| resource != Resource::Disk).map(|workload| (workload, self.invocations(workload, target)));
        let claimed = |(workload, copies): (&Address, usize)| (copies > 0).then(|| (workload.clone(), self.amount(workload, target, limits, resource).saturating_mul(copies as u64)));
        [held.filter_map(&claimed).collect(), busy.filter_map(&claimed).collect()]
    }

    fn shares(&self) -> BTreeMap<(Address, ComputeTarget), Option<Size>> {
        let reduced = self.evidence.machines.iter().filter(|(_, limits)| limits.availability.is_usable()).filter_map(|(machine, limits)| {
            let machine = ComputeTarget::from(machine.clone());
            let is_leaving = |workload: &Address| self.workloads.requested.get(workload).is_some_and(|demand| !demand.targets.contains_key(&machine) && !demand.is_task());
            let held = self.present.iter().filter(|(workload, _)| !is_leaving(workload));
            let held = held.filter_map(|(workload, on)| Some((workload, self.amount(workload, &machine, limits, Resource::Memory).saturating_mul(on.on(&machine)?.get() as u64))));
            let (elastic, fixed): (Vec<_>, Vec<_>) = held.partition(|(workload, _)| self.demand(workload).elastic().is_some() && self.is_bound(workload));
            let [wanted, fixed] = [&elastic, &fixed].map(|claims| claims.iter().map(|(_, bytes)| u128::from(*bytes)).sum::<u128>());
            let left = u128::from(limits.capacity(Resource::Memory)?).saturating_sub(fixed);
            let share = move |bytes: u64| u64::try_from((u128::from(bytes) * left).checked_div(wanted)?).ok().and_then(NonZero::new).map(Size);
            Some(elastic.into_iter().filter(move |_| wanted > left).map(move |(workload, bytes)| ((workload.clone(), machine.clone()), share(bytes))))
        });
        reduced.flatten().collect()
    }

    fn is_bound(&self, workload: &Address) -> bool {
        let candidates = self.workloads.requested.get(workload).map(|demand| demand.targets.len()).or_else(|| Some(self.present.get(workload)?.0.len()));
        candidates == Some(1) || !self.evidence.workload(workload).stored.is_empty()
    }

    // --- [PATHS]

    pub(super) fn joins(&self, prerequisite: &Prerequisite, from: &Address, to: &Address) -> bool {
        let ends @ [dialing, answering] = if prerequisite.is_entry() { [to, from] } else { [from, to] };
        let is_usable = |host: &Address| ComputeTarget::try_from(host).ok().is_none_or(|target| self.evidence.availability(&target).is_usable());
        ends.into_iter().all(is_usable) && (from == to || !prerequisite.is_local() && self.joined.contains(&(dialing.clone(), answering.clone())))
    }

    // --- [ASSIGNED]

    pub(crate) fn assigned(&self) -> impl Iterator<Item = (&Address, &Assignment)> { self.evidence.workloads.iter().filter_map(|(workload, known)| Some((workload, known.assigned.as_ref()?))) }

    pub(crate) fn assignment(&self, workload: &Address) -> Option<&Assignment> { self.evidence.workload(workload).assigned.as_ref() }

    pub(crate) fn served<'on>(&'on self, workload: &Address) -> impl Iterator<Item = &'on ComputeTarget> + use<'on> {
        let targets = self.assignment(workload).into_iter().flat_map(|on| &on.0);
        targets.filter(move |(target, copies)| **copies > 0 || self.evidence.availability(target).is_in_service()).map(|(target, _)| target)
    }

    pub(crate) fn hosts<'on>(&'on self, workload: &Address) -> impl Iterator<Item = &'on Id<{ Kind::Machine }>> + use<'on> { self.served(workload).filter_map(ComputeTarget::try_as_machine_ref) }

    pub(crate) fn servers(&self, instance: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let is_lost = |on: &&Id<{ Kind::Machine }>| self.evidence.machines.get(*on).is_some_and(|limits| limits.availability == Availability::Lost);
        self.hosts(instance).chain(self.evidence.workload(instance).stored.iter().filter(is_lost)).cloned().collect()
    }

    pub(crate) fn mounts<'on>(&'on self, filesystem: Option<&Id<{ Kind::SharedFilesystem }>>, client: &Address) -> impl Iterator<Item = &'on ComputeTarget> + use<'on> {
        let Self { fleet, workloads, evidence, .. } = self;
        let server = filesystem.and_then(|filesystem| fleet.filesystem_server(&filesystem.into()));
        let is_answering = server.as_ref().and_then(|server| ComputeTarget::try_from(server).ok()).is_none_or(|machine| evidence.availability(&machine).is_usable());
        let path = workloads.prerequisites.iter().find(|Prerequisite { link, .. }| is_answering && link.from == *client && Some(&link.to) == server.as_ref());
        let on = self.assignment(client);
        let stands = move |target: &ComputeTarget| on.is_some_and(|on| on.on(target).is_some());
        let reaches = move |target: &ComputeTarget| target.try_as_cluster_ref().is_some() || path.is_none_or(|path| self.joins(path, &target.into(), &path.link.to));
        self.served(client).filter(move |target| stands(target) || reaches(target))
    }

    pub(crate) fn fronts(&self, instances: &[Instance<Hosting>]) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<Address>> {
        let storing = instances.iter().filter(|instance| interface(instance.category).is_proxied).flat_map(|instance| instance.hosting.machines().map(move |on| (on.clone(), [instance.address()])));
        let calls = self.workloads.calls().filter(|_| self.fleet.is_distributed());
        grouped(storing.chain(calls.flat_map(|[caller, called]| self.hosts(caller).map(move |on| (on.clone(), [called.clone()])))))
    }

    pub(super) fn relays(&self) -> BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>> {
        let relays = self.workloads.relays.iter();
        relays.map(|(database, relaying)| (database.clone(), relaying.iter().flat_map(|workload| self.hosts(workload)).cloned().collect())).collect()
    }

    pub(super) fn crossed(&self) -> BTreeSet<(Address, Address)> {
        let hosts = |target: &ComputeTarget| self.fleet.hosts(target).into_iter().flatten().map(Address::from).collect_vec();
        let stands = |workload: &Address| match ComputeTarget::try_from(workload) {
            Ok(target) => hosts(&target),
            Err(_) if workload.kind() == Kind::SharedFilesystem => vec![workload.clone()],
            Err(_) => self.served(workload).flat_map(hosts).collect(),
        };
        let crossed = self.workloads.prerequisites.iter().filter(|prerequisite| !prerequisite.is_local()).flat_map(|prerequisite| {
            let Link { from, to, .. } = &prerequisite.link;
            let (dialing, answering) = if prerequisite.is_entry() { (to, from) } else { (from, to) };
            stands(dialing).into_iter().cartesian_product(stands(answering)).collect_vec()
        });
        crossed.filter(|ends| self.joined.contains(ends)).collect()
    }

    // --- [RESERVATIONS]

    pub(super) fn allocations(&self) -> Vec<Allocation> {
        let held = self.assigned().flat_map(|(workload, on)| {
            on.running().filter_map(move |(target, copies)| {
                let machine = target.try_as_machine_ref()?.clone();
                Some(Allocation { machine, workload: workload.clone(), copies: copies.get(), compute: self.compute(workload, target) })
            })
        });
        held.sorted_by(|one, next| one.machine.cmp(&next.machine)).collect()
    }

    pub(super) fn reserved(&self, allocations: &[Allocation]) -> BTreeMap<Id<{ Kind::Machine }>, Reserved> {
        let Self { workloads, evidence, .. } = self;
        let ranges = self.assigned().filter(|(workload, _)| !self.is_clustered(workload)).filter_map(|(workload, _)| Some((workload, workloads.get(workload)?)));
        let ranges = ranges.filter_map(|(workload, demand)| Some((workload, (demand, demand.scale?.share)))).collect::<BTreeMap<_, _>>();
        let shares = ranges.iter().flat_map(|(&workload, &(demand, share))| {
            let observed = &evidence.workload(workload).compute;
            let largest = observed.values().copied().reduce(Compute::reserve);
            let machines = demand.targets.keys().filter_map(|target| Some((target.try_as_machine_ref()?, target)));
            machines.map(move |(machine, target)| (machine.clone(), [(workload, demand.running(observed.get(target).copied().or(largest)), share)]))
        });
        let fixed = allocations.iter().filter(|held| !ranges.contains_key(&held.workload)).map(|Allocation { machine, workload, copies, compute }| {
            let least = workloads.get(workload).and_then(Demand::elastic).or(compute.memory);
            (machine.clone(), [(workload, Compute { memory: least, ..*compute }, *copies)])
        });
        let reserved = grouped::<_, _, Vec<_>>(shares.chain(fixed)).into_iter().map(|(machine, parts)| {
            let unstated = parts.iter().cartesian_product([Resource::Cpu, Resource::Memory]).filter(|((_, compute, _), resource)| compute.amount(*resource) == 0);
            let unstated = grouped(unstated.map(|(&(workload, ..), resource)| (resource, [workload.clone()])));
            (machine, Reserved { compute: Compute::total(&parts.iter().map(|&(_, compute, copies)| (compute, copies))), unstated })
        });
        reserved.collect()
    }

    pub(super) fn budgets(&self, instances: &[Instance<Hosting>], allocations: &[Allocation]) -> BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, Size>> {
        let is_sharing = |(instance, engine): &(&Instance<Hosting>, ServiceEngine)| instance.memory.is_none() && *engine == ServiceEngine::Postgres;
        let servers = instances.iter().filter_map(|instance| Some((instance, instance.hosting.engine()?)));
        let servers = servers.flat_map(|server| server.0.hosting.machines().map(move |on| (on.clone(), [server])));
        let budgets = grouped::<_, _, Vec<_>>(servers).into_iter().map(|(machine, servers)| {
            let share = || {
                let limits = self.evidence.machines.get(&machine).filter(|_| !self.fleet.is_member(&machine))?;
                let taken = allocations.iter().filter(|held| held.machine == machine).map(|held| {
                    let memory = self.workloads.get(&held.workload).and_then(Demand::elastic).max(held.compute.memory);
                    memory.map_or(0, |Size(bytes)| bytes.get().saturating_mul(held.copies as u64))
                });
                let left = limits.memory_bytes?.checked_sub(limits.reserved_bytes)?.saturating_sub(taken.fold(0, u64::saturating_add));
                left.checked_div(servers.iter().filter(|server| is_sharing(server)).count() as u64)
            };
            let share = share().unwrap_or_default();
            let budgets = servers.iter().filter_map(|server| {
                let (instance, engine) = server;
                let own = || Some(Size(engine.memory(instance.category)?.0.saturating_add(if is_sharing(server) { share } else { 0 })));
                Some((instance.address(), instance.memory.or_else(own)?))
            });
            let budgets = budgets.collect::<BTreeMap<_, _>>();
            (machine, budgets)
        });
        budgets.filter(|(_, budgets)| !budgets.is_empty()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn proxy(machine: &Id<{ Kind::Machine }>) -> Address { reverse_proxy(Some(machine.name()), |engine| engine).address() }
