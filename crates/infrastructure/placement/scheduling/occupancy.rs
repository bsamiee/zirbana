use core::cmp::Reverse;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::errors::Site;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_costs::rates::Rate;
use zirbana_reachability::networks::Links;

use super::program::{Range, whole};
use super::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::Assignment;
use crate::catalog::ServiceEngine;
use crate::inventory::{Availability, Compute, Evidence, Limits, Resource};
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
    pub members: Vec<Id<{ Kind::Machine }>>,
    pub least: usize,
    pub spend: Option<Rate>,
}

impl Fleet {
    pub(super) fn pool(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Pool> { self.pools.iter().find(|pool| pool.members.contains(machine)) }

    pub(super) fn is_clustered(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.clusters.values().any(|members| members.contains(machine)) }
}

// --- [OCCUPANCY]

#[derive(Debug, Clone, Copy)]
pub(super) struct Holding<'held> {
    pub workload: &'held Address,
    pub demand: &'held Demand,
    pub copies: usize,
    pub compute: Compute,
}

#[derive(Debug)]
pub(super) struct Occupancy<'held> {
    pub fleet: &'held Fleet,
    pub workloads: &'held Workloads,
    pub evidence: &'held Evidence,
    links: Links<Address>,
    present: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>,
    staying: BTreeMap<Address, Demand>,
    callers: BTreeSet<&'held Address>,
    mounting: BTreeSet<&'held Address>,
    shares: BTreeMap<(Address, Id<{ Kind::Machine }>), Option<Size>>,
}

impl<'held> Occupancy<'held> {
    pub(super) fn new(fleet: &'held Fleet, workloads: &'held Workloads, evidence: &'held Evidence, links: Links<Address>) -> Self {
        let entered = fleet.entrances.iter().map(|machine| (Address::from(machine), BTreeMap::from([(machine.clone(), 1)])));
        let present = evidence.locations().into_iter().chain(entered).collect::<BTreeMap<_, _>>();
        let staying = present.keys().filter(|workload| !workloads.requested.contains_key(*workload)).map(|workload| {
            let known = workloads.others.get(workload).cloned().unwrap_or_default();
            let server = evidence.servers.get(workload).filter(|_| known.reserved.memory.is_none() && evidence.runs(workload));
            let demand = match server {
                _ if workload.kind() == Kind::Machine => Demand::server(ServiceKind::ReverseProxy, ServiceEngine::Traefik, Compute { .. }),
                Some(&(category, engine)) if category != ServiceKind::ReverseProxy => Demand::server(category, engine, known.declared),
                Some(_) | None => known,
            };
            (workload.clone(), demand)
        });
        let callers = workloads.calls.iter().filter(|_| fleet.is_distributed).map(|(_, caller)| caller).collect();
        let mounting = workloads.prerequisites.iter().map(|prerequisite| &prerequisite.link).filter(|link| link.to.kind() == Kind::Volume).map(|link| &link.from).collect();
        let staying = staying.collect();
        let unshared = Self { fleet, workloads, evidence, links, present, staying, callers, mounting, shares: BTreeMap::new() };
        Self { shares: unshared.shares(), ..unshared }
    }

    // --- [WORKLOADS]

    pub(super) fn holdings(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = Holding<'_>> {
        let front = proxy(machine);
        self.staying.iter().filter(move |(workload, _)| **workload != front).filter_map(move |(workload, demand)| {
            let copies = *self.present.get(workload)?.get(machine)?;
            let compute = demand.running(self.observed(workload, machine));
            Some(Holding { workload, demand, copies, compute: self.shared(workload, machine, compute) })
        })
    }

    pub(super) fn requested(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = Holding<'_>> {
        self.workloads.requested.iter().filter(move |(_, demand)| demand.machines.contains_key(machine) || demand.is_task()).map(move |(workload, demand)| {
            let compute = demand.starting(self.observed(workload, machine));
            let copies = if demand.is_task() { self.evidence.copies(workload, machine) } else { 0 };
            Holding { workload, demand, copies, compute: self.shared(workload, machine, compute) }
        })
    }

    pub(super) fn starting(&self, machine: &Id<{ Kind::Machine }>, resource: Resource) -> impl Iterator<Item = Holding<'_>> {
        self.requested(machine).filter(move |holding| holding.copies == 0 || resource == Resource::Disk)
    }

    pub(super) fn staying(&self) -> impl Iterator<Item = (&Address, &BTreeMap<Id<{ Kind::Machine }>, usize>)> {
        self.staying.keys().filter_map(|workload| Some((workload, self.present.get(workload)?)))
    }

    pub(super) fn movable(&self) -> impl Iterator<Item = (&'held Address, &'held Demand)> {
        let Workloads { requested, others, clustered, .. } = self.workloads;
        let staying = others.iter().filter(move |(workload, _)| self.evidence.lists(workload));
        let processes = requested.iter().chain(staying).filter(|(workload, demand)| workload.kind() == Kind::Process && !demand.is_task());
        processes.filter(move |(workload, _)| !clustered.contains_key(*workload) && !self.mounting.contains(*workload))
    }

    pub(super) fn place(&self, workload: &Address) -> Option<BTreeSet<Id<{ Kind::Machine }>>> {
        match (Id::try_from(workload), self.workloads.clustered.get(workload)) {
            (Ok(machine), _) => Some(BTreeSet::from([machine])),
            (Err(_), Some(cluster)) => self.fleet.clusters.get(cluster).filter(|members| !members.is_empty()).cloned(),
            (Err(_), None) if self.workloads.others.get(workload).is_some_and(Demand::is_asleep) && !self.present.contains_key(workload) => None,
            (Err(_), None) => Some(self.present.get(workload).map_or_default(|hosts| hosts.keys().cloned().collect())),
        }
    }

    pub(super) fn kept(&self, pool: &'held Pool) -> impl Iterator<Item = &'held Id<{ Kind::Machine }>> {
        let owned = pool.members.iter().filter_map(|machine| {
            let rank = match self.evidence.availability(machine) {
                Availability::Absent | Availability::Unordered => return None,
                Availability::Lost => 0,
                Availability::Retiring => 1,
                Availability::Unreachable => 2,
                Availability::Ordered => 3,
                Availability::Cordoned | Availability::Active => 4,
            };
            Some((Reverse((rank, self.present.values().filter(|hosts| hosts.contains_key(machine)).count())), machine))
        });
        owned.sorted_by_key(|&(rank, _)| rank).take(pool.least).map(|(_, machine)| machine)
    }

    pub(super) fn is_cordoned(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        matches!((self.evidence.availability(machine), self.fleet.pool(machine)), (Availability::Cordoned, _) | (Availability::Retiring, None))
    }

    pub(super) fn range(&self, workload: &Address, demand: &Demand, (machine, range): (&Id<{ Kind::Machine }>, Range)) -> Range {
        let stored = self.stored(workload, demand);
        let is_kept = stored.contains(&machine.name()) && stored.len() <= demand.copies.least as usize;
        let kept = Range { least: range.least.max(is_kept.into()), ..range };
        let is_left_out = range.most == 0 && self.evidence.availability(machine) == Availability::Lost;
        self.evidence.assigned.get(workload).filter(|_| !is_left_out).map_or(kept, |assigned| Range::exactly(whole(assigned.on(machine).map_or(0, NonZero::get))))
    }

    fn stored(&self, workload: &Address, demand: &Demand) -> BTreeSet<&'held Name> {
        let is_left_out = |name: &Name| demand.machines.iter().any(|(machine, range)| machine.name() == name && range.most == 0);
        self.evidence.retained.get(workload).into_iter().flatten().filter(|name| !is_left_out(name)).collect()
    }

    pub(super) fn joins(&self, prerequisite: &Prerequisite, from: &Address, to: &Address) -> bool {
        let ends @ [dialing, answering] = if prerequisite.is_entry() { [to, from] } else { [from, to] };
        let is_usable = |host: &Address| Id::<{ Kind::Machine }>::try_from(host).ok().is_none_or(|machine| self.evidence.availability(&machine).is_usable());
        ends.into_iter().all(is_usable) && (from == to || !prerequisite.is_local() && !self.links.between(dialing, answering).is_empty())
    }

    pub(super) fn unsuitable(&self, workload: &Address, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Option<String> {
        let name = machine.name();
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

    fn observed(&self, workload: &Address, machine: &Id<{ Kind::Machine }>) -> Option<Compute> { self.evidence.compute.get(workload)?.get(machine.name()).copied() }

    // --- [PROXIES]

    pub(super) fn is_front(&self, workload: &Address, demand: &Demand) -> bool { demand.is_proxied() || self.callers.contains(workload) }

    pub(super) fn is_fronted(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let is_running = |workload: &Address| self.present.get(workload).is_some_and(|hosts| hosts.contains_key(machine));
        is_running(&proxy(machine)) || self.holdings(machine).any(|Holding { workload, demand, .. }| self.is_front(workload, demand))
    }

    pub(super) fn prepared_fronts(&self) -> BTreeSet<&'held Id<{ Kind::Machine }>> {
        let calling = self.movable().filter(|(workload, demand)| self.is_front(workload, demand)).flat_map(|(_, demand)| demand.machines.keys());
        calling.filter(|machine| self.evidence.availability(machine).is_in_service() && !self.is_fronted(machine)).collect()
    }

    // --- [CAPACITY]

    pub(super) fn room(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> i128 {
        let sum = |claims: BTreeMap<Address, u64>| claims.into_values().map(i128::from).sum::<i128>();
        let capacity = i128::from(limits.capacity(resource).unwrap_or_default());
        (capacity - sum(self.held(machine, limits, resource))).max(0) - sum(self.busy(machine, limits, resource))
    }

    pub(super) fn held(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> BTreeMap<Address, u64> {
        let proxied = proxy_bytes(limits, resource).filter(|_| self.is_fronted(machine)).map(|bytes| (proxy(machine), bytes));
        self.holdings(machine).map(|holding| claimed(holding, limits, resource)).filter(|(_, amount)| *amount > 0).chain(proxied).collect()
    }

    pub(super) fn busy(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> BTreeMap<Address, u64> {
        let active = self.requested(machine).filter(|holding| holding.copies > 0 && resource != Resource::Disk);
        active.map(|holding| claimed(holding, limits, resource)).filter(|(_, amount)| *amount > 0).collect()
    }

    pub(super) fn budgets(&self, instances: &[Instance<Hosting>], assigned: &BTreeMap<Address, Assignment>) -> BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>> {
        let sharing = instances.iter().filter(|instance| instance.memory.is_none() && instance.hosting.engine() == Some(ServiceEngine::Postgres)).collect_vec();
        let share = |machine: &Id<{ Kind::Machine }>| {
            let Size(capacity) = self.evidence.machines.get(machine.name()).filter(|_| !self.fleet.is_clustered(machine))?.service_capacity()?;
            let servers = sharing.iter().filter(|instance| instance.hosting.runs_on(machine.name())).count() as u64;
            capacity.get().saturating_sub(self.memory(machine, assigned)).checked_div(servers)
        };
        let budgets = instances.iter().filter_map(|instance| Some((instance, instance.hosting.engine()?))).map(|(instance, engine)| {
            let budget = |machine: &Id<{ Kind::Machine }>| {
                let left = share(machine).filter(|_| engine == ServiceEngine::Postgres).unwrap_or_default();
                instance.memory.or_else(|| Some(Size(engine.memory(instance.category)?.0.saturating_add(left))))
            };
            (instance.address(), instance.hosting.machines().filter_map(|machine| Some((machine.clone(), budget(machine)?))).collect::<BTreeMap<_, _>>())
        });
        budgets.filter(|(_, budgets)| !budgets.is_empty()).collect()
    }

    fn memory(&self, machine: &Id<{ Kind::Machine }>, assigned: &BTreeMap<Address, Assignment>) -> u64 {
        let bytes = |Holding { demand, compute, .. }: Holding<'_>, copies: usize| demand.elastic().max(compute.memory).map_or(0, |Size(bytes)| bytes.get().saturating_mul(copies as u64));
        let is_calling = |(workload, on): (&Address, &Assignment)| self.workloads.get(workload).is_some_and(|demand| self.is_front(workload, demand)) && on.hosts().any(|on| on == machine);
        let is_fronted = self.is_fronted(machine) || assigned.iter().any(is_calling);
        let proxied = ServiceEngine::Traefik.memory(ServiceKind::ReverseProxy).filter(|_| is_fronted).map_or(0, |Size(bytes)| bytes.get());
        let staying = self.holdings(machine).map(|holding| bytes(holding, holding.copies));
        let requested = self.requested(machine).map(|holding| {
            let placed = assigned.get(holding.workload).and_then(|assigned| assigned.on(machine)).map_or(0, NonZero::get);
            bytes(holding, holding.copies.max(placed))
        });
        staying.chain(requested).fold(proxied, u64::saturating_add)
    }

    fn shared(&self, workload: &Address, machine: &Id<{ Kind::Machine }>, compute: Compute) -> Compute {
        self.shares.get(&(workload.clone(), machine.clone())).map_or(compute, |&memory| Compute { memory, ..compute })
    }

    fn shares(&self) -> BTreeMap<(Address, Id<{ Kind::Machine }>), Option<Size>> {
        let reduced = self.evidence.machines.iter().filter(|(_, limits)| limits.availability.is_usable()).filter_map(|(name, limits)| {
            let machine = Id::try_from(name.clone()).ok()?;
            let changing = self.requested(&machine).filter_map(|holding| Some(Holding { copies: *self.present.get(holding.workload)?.get(&machine)?, ..holding }));
            let present = self.holdings(&machine).chain(changing).collect_vec();
            let is_fronted = self.is_fronted(&machine) || present.iter().any(|holding| self.is_front(holding.workload, holding.demand));
            let capacity = u128::from(limits.capacity(Resource::Memory)?).saturating_sub(proxy_bytes(limits, Resource::Memory).filter(|_| is_fronted).unwrap_or_default().into());
            let (elastic, fixed): (Vec<_>, Vec<_>) = present.into_iter().partition(|holding| holding.demand.elastic().is_some() && self.is_bound(holding.workload, holding.demand));
            let claims = |holdings: Vec<Holding<'_>>| holdings.into_iter().map(|holding| claimed(holding, limits, Resource::Memory)).collect_vec();
            let (elastic, fixed) = (claims(elastic), claims(fixed));
            let [wanted, fixed] = [&elastic, &fixed].map(|claims| claims.iter().map(|(_, bytes)| u128::from(*bytes)).sum::<u128>());
            let left = capacity.saturating_sub(fixed);
            let share = move |bytes: u64| u64::try_from((u128::from(bytes) * left).checked_div(wanted)?).ok().and_then(NonZero::new).map(Size);
            Some(elastic.into_iter().filter(move |_| wanted > left).map(move |(workload, bytes)| ((workload, machine.clone()), share(bytes))))
        });
        reduced.flatten().collect()
    }

    fn is_bound(&self, workload: &Address, demand: &Demand) -> bool {
        let candidates = self.staying.get(workload).and_then(|_| self.present.get(workload)).map_or(demand.machines.len(), BTreeMap::len);
        candidates == 1 || self.evidence.retained.contains_key(workload)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn proxy(machine: &Id<{ Kind::Machine }>) -> Address { reverse_proxy(Some(machine.name()), |engine| engine).address() }

pub(super) fn proxy_bytes(limits: &Limits, resource: Resource) -> Option<u64> {
    let memory = ServiceEngine::Traefik.memory(ServiceKind::ReverseProxy).filter(|_| resource == Resource::Memory && limits.memory_bytes.is_some());
    memory.map(|Size(bytes)| bytes.get())
}

pub(super) fn amount(Holding { demand, compute, .. }: Holding<'_>, limits: &Limits, resource: Resource) -> u64 { limits.capacity(resource).map_or(demand.declared, |_| compute).amount(resource) }

fn claimed(holding: Holding<'_>, limits: &Limits, resource: Resource) -> (Address, u64) { (holding.workload.clone(), amount(holding, limits, resource).saturating_mul(holding.copies as u64)) }
