use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::errors::{Site, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_costs::rates::Rate;

use super::Reserved;
use super::program::{Range, whole};
use super::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::{Assignment, Located};
use crate::catalog::{ServiceEngine, interface};
use crate::inventory::{Availability, Compute, Evidence, Limits, Resource};
use crate::links::Link;
use crate::services::{Hosting, Instance, ServicePlacement, reverse_proxy};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FLEETS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Fleet {
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub ports: BTreeMap<(Id<{ Kind::Machine }>, NonZero<u16>), Site>,
    pub pools: Vec<Pool>,
    pub clusters: BTreeMap<Id<{ Kind::Cluster }>, BTreeSet<Id<{ Kind::Machine }>>>,
    pub filesystems: BTreeMap<Address, Address>,
    pub is_distributed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pool {
    pub id: Id<{ Kind::MachinePool }>,
    pub members: Vec<ComputeTarget>,
    pub least: usize,
    pub spend: Option<Rate>,
}

impl Fleet {
    pub(super) fn pool(&self, target: &ComputeTarget) -> Option<&Pool> { self.pools.iter().find(|pool| pool.members.contains(target)) }

    pub(super) fn claim(&self, target: &ComputeTarget, port: NonZero<u16>) -> Option<&Site> { self.ports.get(&(target.try_as_machine_ref()?.clone(), port)) }

    pub(super) fn is_member(&self, target: &ComputeTarget) -> bool { target.try_as_machine_ref().is_some_and(|machine| self.clusters.values().any(|members| members.contains(machine))) }

    pub(super) fn hosts<'target>(&'target self, target: &'target ComputeTarget) -> Option<Vec<&'target Id<{ Kind::Machine }>>> {
        match target {
            ComputeTarget::Machine(machine) => Some(vec![machine]),
            ComputeTarget::Cluster(cluster) => self.clusters.get(cluster).filter(|members| !members.is_empty()).map(|members| members.iter().collect()),
        }
    }
}

// --- [OCCUPANCY]

#[derive(Debug, Clone, Copy)]
pub(super) struct Holding<'held> {
    pub workload: &'held Address,
    pub demand: &'held Demand,
    pub copies: usize,
    pub compute: Compute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Occupancy {
    pub(super) fleet: Fleet,
    pub(super) workloads: Workloads,
    pub(super) evidence: Evidence,
    joined: BTreeSet<(Address, Address)>,
    present: BTreeMap<Address, Assignment>,
    staying: BTreeMap<Address, Demand>,
    shares: BTreeMap<(Address, ComputeTarget), Option<Size>>,
}

impl Occupancy {
    pub(super) fn new(fleet: Fleet, workloads: Workloads, evidence: Evidence, joined: BTreeSet<(Address, Address)>) -> Self {
        let entered = fleet.entrances.iter().map(|machine| (Address::from(machine), machine.places()));
        let mut present = evidence.assignments().into_iter().chain(entered).collect::<BTreeMap<_, _>>();
        let staying = present.iter().filter(|(workload, _)| !workloads.requested.contains_key(*workload)).map(|(workload, on)| {
            let known = workloads.others.get(workload).cloned().unwrap_or_default();
            let server = evidence.servers.get(workload).filter(|_| known.reserved.memory.is_none() && evidence.runs(workload));
            let demand = match server {
                _ if workload.kind() == Kind::Machine => Demand::server(ServiceKind::ReverseProxy, ServiceEngine::Traefik, Compute { .. }),
                _ if on.machines().any(|machine| proxy(machine) == *workload) => Demand::proxy(),
                Some(&(category, engine)) => Demand::server(category, engine, known.declared),
                None => known,
            };
            (workload.clone(), demand)
        });
        let mut staying = staying.collect::<BTreeMap<_, _>>();
        let proxied = staying.iter().filter(|(_, demand)| demand.is_proxied).filter_map(|(workload, _)| present.get(workload)).flat_map(Assignment::running);
        let proxied = proxied.filter_map(|(target, _)| target.try_as_machine_ref()).map(|machine| (proxy(machine), machine.places())).collect::<BTreeMap<_, _>>();
        staying.extend(proxied.keys().map(|proxy| (proxy.clone(), Demand::proxy())));
        present.extend(proxied);
        let unshared = Self { fleet, workloads, evidence, joined, present, staying, shares: BTreeMap::new() };
        Self { shares: unshared.shares(), ..unshared }
    }

    // --- [WORKLOADS]

    pub(super) fn holdings(&self, target: &ComputeTarget) -> impl Iterator<Item = Holding<'_>> {
        self.staying.iter().filter_map(move |(workload, demand)| {
            let copies = self.present.get(workload)?.on(target)?.get();
            Some(Holding { workload, demand, copies, compute: self.compute(workload, target) })
        })
    }

    pub(super) fn requested(&self, target: &ComputeTarget) -> impl Iterator<Item = Holding<'_>> {
        self.workloads.requested.iter().filter(move |(_, demand)| demand.targets.contains_key(target) || demand.is_task()).map(move |(workload, demand)| {
            let copies = if demand.is_task() { self.evidence.copies(workload, target) } else { 0 };
            Holding { workload, demand, copies, compute: self.compute(workload, target) }
        })
    }

    pub(super) fn starting(&self, target: &ComputeTarget, resource: Resource) -> impl Iterator<Item = Holding<'_>> {
        self.requested(target).filter(move |holding| holding.copies == 0 || resource == Resource::Disk)
    }

    pub(super) fn staying(&self) -> impl Iterator<Item = (&Address, &Assignment)> { self.staying.keys().filter_map(|workload| Some((workload, self.present.get(workload)?))) }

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

    pub(super) fn kept<'held>(&'held self, pool: &'held Pool) -> impl Iterator<Item = &'held ComputeTarget> {
        let owned = pool.members.iter().filter_map(|machine| {
            let rank = match self.evidence.availability(machine) {
                Availability::Absent | Availability::Unordered => return None,
                Availability::Lost => 0,
                Availability::Retiring => 1,
                Availability::Unreachable => 2,
                Availability::Ordered => 3,
                Availability::Cordoned | Availability::Active => 4,
            };
            Some((Reverse((rank, self.present.values().filter(|on| on.0.contains_key(machine)).count())), machine))
        });
        owned.sorted_by_key(|&(rank, _)| rank).take(pool.least).map(|(_, machine)| machine)
    }

    pub(super) fn is_cordoned(&self, target: &ComputeTarget) -> bool {
        matches!((self.evidence.availability(target), self.fleet.pool(target)), (Availability::Cordoned, _) | (Availability::Retiring, None))
    }

    pub(super) fn range(&self, workload: &Address, demand: &Demand, target: &ComputeTarget, range: Range) -> Range {
        let stored = self.stored(workload, demand);
        let any = match target {
            ComputeTarget::Cluster(_) => demand.seated(),
            ComputeTarget::Machine(_) if demand.is_asleep() => Range::up_to(1),
            ComputeTarget::Machine(machine) => Range { least: range.least.max((stored.contains(&machine.name()) && stored.len() <= demand.copies.least as usize).into()), ..range },
        };
        let is_left_out = range.most == 0 && self.evidence.availability(target) == Availability::Lost;
        let assigned = self.evidence.assigned.get(workload).filter(|_| !is_left_out && !demand.is_asleep());
        assigned.map_or(any, |assigned| Range::exactly(whole(assigned.on(target).map_or(0, NonZero::get))))
    }

    fn stored(&self, workload: &Address, demand: &Demand) -> BTreeSet<&Name> {
        let is_left_out = |name: &Name| demand.targets.iter().any(|(target, range)| target.try_as_machine_ref().is_some_and(|machine| machine.name() == name) && range.most == 0);
        self.evidence.retained.get(workload).into_iter().flatten().filter(|name| !is_left_out(name)).collect()
    }

    pub(super) fn unsuitable(&self, workload: &Address, demand: &Demand, name: &Name) -> Option<String> {
        let Some(limits) = self.evidence.machines.get(name) else { return Some("its availability is unobserved".to_owned()) };
        let stored = Some(self.stored(workload, demand)).filter(|stored| !stored.is_empty() && !stored.contains(&name) && stored.len() >= demand.copies.most as usize);
        let is_incompatible = workload.ancestors().any(|part| limits.incompatible.contains(&part));
        match (stored, limits.incompatible.intersection(&demand.requirements).next()) {
            _ if !limits.availability.is_usable() => Some("the machine is unavailable".to_owned()),
            (Some(stored), _) => Some(format!("its retained data is on {}", stored.iter().format(", "))),
            _ if is_incompatible => Some("the machine cannot meet its runtime requirements".to_owned()),
            (None, Some(source)) => Some(format!("the machine cannot meet the requirements of {source}")),
            (None, None) => None,
        }
    }

    // --- [PROXIES]

    pub(super) fn is_fronted(&self, target: &ComputeTarget) -> bool { target.try_as_machine_ref().is_some_and(|machine| self.present.contains_key(&proxy(machine))) }

    pub(super) fn prepared_fronts(&self) -> BTreeSet<&ComputeTarget> {
        let calling = self.movable().filter(|(_, demand)| demand.is_proxied).flat_map(|(_, demand)| demand.targets.keys()).filter(|target| target.try_as_machine_ref().is_some());
        calling.filter(|machine| self.evidence.availability(machine).is_in_service() && !self.is_fronted(machine)).collect()
    }

    // --- [CAPACITY]

    fn compute(&self, workload: &Address, target: &ComputeTarget) -> Compute {
        let observed = self.evidence.compute.get(workload).zip(target.try_as_machine_ref()).and_then(|(held, machine)| held.get(machine.name())).copied();
        let compute = match (self.workloads.requested.get(workload), self.staying.get(workload)) {
            (Some(demand), _) => demand.starting(observed),
            (None, Some(demand)) => demand.running(observed),
            (None, None) => Demand::proxy().running(observed),
        };
        self.shares.get(&(workload.clone(), target.clone())).map_or(compute, |&memory| Compute { memory, ..compute })
    }

    pub(super) fn room(&self, machine: &ComputeTarget, limits: &Limits, resource: Resource) -> i128 {
        let [held, busy] = self.claims(machine, limits, resource).map(|claims| claims.into_iter().map(|(_, amount)| i128::from(amount)).sum::<i128>());
        (i128::from(limits.capacity(resource).unwrap_or_default()) - held).max(0) - busy
    }

    pub(super) fn claims(&self, machine: &ComputeTarget, limits: &Limits, resource: Resource) -> [Vec<(Address, u64)>; 2] {
        let busy = self.requested(machine).filter(|holding| holding.copies > 0 && resource != Resource::Disk);
        [self.holdings(machine).collect_vec(), busy.collect_vec()].map(|holdings| holdings.into_iter().map(|holding| claimed(holding, limits, resource)).collect())
    }

    fn shares(&self) -> BTreeMap<(Address, ComputeTarget), Option<Size>> {
        let reduced = self.evidence.machines.iter().filter(|(_, limits)| limits.availability.is_usable()).filter_map(|(name, limits)| {
            let machine = ComputeTarget::from(Id::<{ Kind::Machine }>::try_from(name.clone()).ok()?);
            let changing = self.requested(&machine).filter_map(|holding| Some(Holding { copies: self.present.get(holding.workload)?.on(&machine)?.get(), ..holding }));
            let held = self.holdings(&machine).chain(changing).partition::<Vec<_>, _>(|holding| holding.demand.elastic().is_some() && self.is_bound(holding.workload, holding.demand));
            let [elastic, fixed] = <[_; 2]>::from(held).map(|holdings| holdings.into_iter().map(|holding| claimed(holding, limits, Resource::Memory)).collect_vec());
            let [wanted, fixed] = [&elastic, &fixed].map(|claims| claims.iter().map(|(_, bytes)| u128::from(*bytes)).sum::<u128>());
            let left = u128::from(limits.capacity(Resource::Memory)?).saturating_sub(fixed);
            let share = move |bytes: u64| u64::try_from((u128::from(bytes) * left).checked_div(wanted)?).ok().and_then(NonZero::new).map(Size);
            Some(elastic.into_iter().filter(move |_| wanted > left).map(move |(workload, bytes)| ((workload, machine.clone()), share(bytes))))
        });
        reduced.flatten().collect()
    }

    fn is_bound(&self, workload: &Address, demand: &Demand) -> bool {
        let candidates = self.staying.get(workload).and_then(|_| self.present.get(workload)).map_or(demand.targets.len(), |on| on.0.len());
        candidates == 1 || self.evidence.retained.contains_key(workload)
    }

    // --- [PATHS]

    pub(super) fn joins(&self, prerequisite: &Prerequisite, from: &Address, to: &Address) -> bool {
        let ends @ [dialing, answering] = if prerequisite.is_entry() { [to, from] } else { [from, to] };
        let is_usable = |host: &Address| ComputeTarget::try_from(host).ok().is_none_or(|target| self.evidence.availability(&target).is_usable());
        ends.into_iter().all(is_usable) && (from == to || !prerequisite.is_local() && self.joined.contains(&(dialing.clone(), answering.clone())))
    }
}

// --- [ASSIGNED]

impl Occupancy {
    pub(crate) fn served<'on>(&'on self, assigned: &'on BTreeMap<Address, Assignment>, workload: &Address) -> impl Iterator<Item = &'on ComputeTarget> + use<'on> {
        let targets = assigned.get(workload).into_iter().flat_map(|on| &on.0);
        targets.filter(move |(target, copies)| **copies > 0 || self.evidence.availability(target).is_in_service()).map(|(target, _)| target)
    }

    pub(crate) fn hosts<'on>(&'on self, assigned: &'on BTreeMap<Address, Assignment>, workload: &Address) -> impl Iterator<Item = &'on Id<{ Kind::Machine }>> + use<'on> {
        self.served(assigned, workload).filter_map(ComputeTarget::try_as_machine_ref)
    }

    pub(crate) fn mounts<'on>(
        &'on self,
        assigned: &'on BTreeMap<Address, Assignment>,
        filesystem: Option<&Id<{ Kind::SharedFilesystem }>>,
        client: &Address,
    ) -> impl Iterator<Item = &'on ComputeTarget> + use<'on> {
        let server = filesystem.and_then(|filesystem| self.fleet.filesystems.get(&Address::from(filesystem)));
        let is_answering = server.and_then(|server| ComputeTarget::try_from(server).ok()).is_none_or(|machine| self.evidence.availability(&machine).is_usable());
        let path = self.workloads.prerequisites.iter().find(|Prerequisite { link, .. }| is_answering && link.from == *client && Some(&link.to) == server);
        let on = assigned.get(client);
        let stands = move |target: &ComputeTarget| on.is_some_and(|on| on.on(target).is_some());
        let reaches = move |target: &ComputeTarget| target.try_as_cluster_ref().is_some() || path.is_none_or(|path| self.joins(path, &target.into(), &path.link.to));
        self.served(assigned, client).filter(move |target| stands(target) || reaches(target))
    }

    pub(crate) fn fronts(&self, assigned: &BTreeMap<Address, Assignment>, instances: &[Instance<Hosting>]) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<Address>> {
        let storing = instances.iter().filter(|instance| interface(instance.category).is_proxied).flat_map(|instance| instance.hosting.machines().map(move |on| (on.clone(), [instance.address()])));
        let calls = self.workloads.calls.iter().filter(|_| self.fleet.is_distributed);
        grouped(storing.chain(calls.flat_map(|(called, caller)| self.hosts(assigned, caller).map(move |on| (on.clone(), [called.clone()])))))
    }

    pub(super) fn joined(&self, assigned: &BTreeMap<Address, Assignment>) -> BTreeSet<(Address, Address)> {
        let hosts = |target: &ComputeTarget| self.fleet.hosts(target).into_iter().flatten().map(Address::from).collect_vec();
        let stands = |workload: &Address| match ComputeTarget::try_from(workload) {
            Ok(target) => hosts(&target),
            Err(_) if workload.kind() == Kind::SharedFilesystem => vec![workload.clone()],
            Err(_) => self.served(assigned, workload).flat_map(hosts).collect(),
        };
        let joined = self.workloads.prerequisites.iter().filter(|prerequisite| !prerequisite.is_local()).flat_map(|prerequisite| {
            let Link { from, to, .. } = &prerequisite.link;
            let (dialing, answering) = if prerequisite.is_entry() { (to, from) } else { (from, to) };
            stands(dialing).into_iter().cartesian_product(stands(answering)).collect_vec()
        });
        joined.filter(|ends| self.joined.contains(ends)).collect()
    }

    pub(super) fn occupied(&self, assigned: &BTreeMap<Address, Assignment>) -> BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>> {
        let occupied = assigned.iter().flat_map(|(workload, on)| {
            let machines = on.running().filter_map(|(target, copies)| Some((target.try_as_machine_ref()?, target, copies)));
            machines.map(move |(machine, target, copies)| (machine.clone(), [(workload.clone(), (copies.get(), self.compute(workload, target)))]))
        });
        grouped(occupied)
    }

    pub(super) fn reserved(
        &self,
        assigned: &BTreeMap<Address, Assignment>,
        occupied: &BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>>,
    ) -> BTreeMap<Id<{ Kind::Machine }>, Reserved> {
        let ranges = assigned.keys().filter(|workload| !self.is_clustered(workload)).filter_map(|workload| Some((workload, self.workloads.get(workload)?)));
        let ranges = ranges.filter_map(|(workload, demand)| Some((workload, (demand, demand.scale?.share)))).collect::<BTreeMap<_, _>>();
        let shares = ranges.iter().flat_map(|(&workload, &(demand, share))| {
            let observed = self.evidence.compute.get(workload);
            let largest = observed.and_then(|held| held.values().copied().reduce(Compute::reserve));
            let compute = move |machine: &Id<{ Kind::Machine }>| demand.running(observed.and_then(|held| held.get(machine.name())).copied().or(largest));
            demand.targets.keys().filter_map(ComputeTarget::try_as_machine_ref).map(move |machine| (machine.clone(), [(workload, compute(machine), share)]))
        });
        let fixed = occupied.iter().flat_map(|(machine, held)| held.iter().map(move |(workload, &(copies, compute))| (machine, workload, copies, compute)));
        let fixed = fixed.filter(|(_, workload, ..)| !ranges.contains_key(workload)).map(|(machine, workload, copies, compute)| {
            let least = self.workloads.get(workload).and_then(Demand::elastic).or(compute.memory);
            (machine.clone(), [(workload, Compute { memory: least, ..compute }, copies)])
        });
        let parts = grouped::<_, _, Vec<_>>(shares.chain(fixed));
        parts.into_iter().map(|(machine, parts)| (machine, Reserved::new(&parts))).collect()
    }

    pub(super) fn budgets(
        &self,
        instances: &[Instance<Hosting>],
        occupied: &BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>>,
    ) -> BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>> {
        let is_sharing = |instance: &&Instance<Hosting>| instance.memory.is_none() && instance.hosting.engine() == Some(ServiceEngine::Postgres);
        let share = |machine: &Id<{ Kind::Machine }>| {
            let target = ComputeTarget::from(machine.clone());
            let limits = self.evidence.limits(&target).filter(|_| !self.fleet.is_member(&target))?;
            let capacity = limits.memory_bytes?.checked_sub(limits.reserved_bytes)?;
            let taken = occupied.get(machine).into_iter().flatten().map(|(workload, (copies, compute))| {
                let memory = self.workloads.get(workload).and_then(Demand::elastic).max(compute.memory);
                memory.map_or(0, |Size(bytes)| bytes.get().saturating_mul(*copies as u64))
            });
            let servers = instances.iter().filter(is_sharing).filter(|instance| instance.hosting.runs_on(machine.name())).count() as u64;
            capacity.saturating_sub(taken.fold(0, u64::saturating_add)).checked_div(servers)
        };
        let budgets = instances.iter().filter_map(|instance| Some((instance, instance.hosting.engine()?))).map(|(instance, engine)| {
            let budget = |machine: &Id<{ Kind::Machine }>| {
                let left = is_sharing(&instance).then_some(machine).and_then(share).unwrap_or_default();
                instance.memory.or_else(|| Some(Size(engine.memory(instance.category)?.0.saturating_add(left))))
            };
            (instance.address(), instance.hosting.machines().filter_map(|machine| Some((machine.clone(), budget(machine)?))).collect::<BTreeMap<_, _>>())
        });
        budgets.filter(|(_, budgets)| !budgets.is_empty()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn proxy(machine: &Id<{ Kind::Machine }>) -> Address { reverse_proxy(Some(machine.name()), |engine| engine).address() }

pub(super) fn amount(Holding { demand, compute, .. }: Holding<'_>, limits: &Limits, resource: Resource) -> u64 { limits.capacity(resource).map_or(demand.declared, |_| compute).amount(resource) }

fn claimed(holding: Holding<'_>, limits: &Limits, resource: Resource) -> (Address, u64) { (holding.workload.clone(), amount(holding, limits, resource).saturating_mul(holding.copies as u64)) }
