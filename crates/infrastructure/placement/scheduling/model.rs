use core::{iter, net::Ipv4Addr, num::NonZero, ops::RangeInclusive};
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::NEVec;
use strum::VariantArray;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::reference::{Address, Id, Kind};

use super::inventory::{Evidence, Limits, Price, Resource};
use super::solver::{Search, assign};
use super::workloads::{Demand, Prerequisite, Workloads};
use crate::PlanError;
use crate::errors::{PlacementConflict, require_empty};
use crate::network::Routes;
use crate::services::reverse_proxy;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Eligible<'model> {
    pub(super) demand: &'model Demand,
    pub(super) feasible: BTreeMap<&'model Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub(super) excluded: BTreeMap<&'model Id<{ Kind::Machine }>, (bool, PlacementConflict)>,
}

impl<'model> Eligible<'model> {
    fn capacity(&self) -> usize { self.feasible.values().map(RangeInclusive::end).sum() }

    pub(super) fn bounds(&self) -> impl Iterator<Item = (&'model Id<{ Kind::Machine }>, RangeInclusive<usize>)> {
        let capacity = self.capacity();
        self.feasible.iter().map(move |(&machine, copies)| {
            let declared = self.demand.machines.get(machine).map_or(0, |declared| *declared.end());
            let minimum = (self.demand.copies + copies.end()).saturating_sub(capacity).min(declared).max(*copies.start());
            (machine, minimum..=*copies.end())
        })
    }

    fn certain(&self) -> impl Iterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)> {
        self.bounds().map(|(machine, copies)| (self.demand, machine, *copies.start())).filter(|(.., copies)| *copies > 0)
    }

    fn is_settled(&self) -> bool { self.certain().map(|(.., copies)| copies).sum::<usize>() == self.demand.copies }

    fn refusals(&self) -> impl Iterator<Item = PlacementConflict> {
        let (copies, assigned) = (self.demand.copies, self.capacity());
        let count = (assigned < copies).then(|| PlacementConflict::Count { workload: self.demand.workload.clone(), copies, assigned });
        self.excluded.values().filter(move |(required, _)| *required || assigned < copies).map(|(_, reason)| reason.clone()).dedup().chain(count)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Model<'model> {
    pub(super) workloads: &'model Workloads,
    pub(super) evidence: &'model Evidence,
    pub(super) paths: &'model Routes,
    pub(super) ports: &'model BTreeMap<(Id<{ Kind::Machine }>, NonZero<u16>), Site>,
}

impl<'model> Model<'model> {
    pub(super) fn neighbors(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'model Demand, usize)> + Clone {
        self.workloads.current.values().filter_map(move |demand| Some((demand, *demand.machines.get(machine)?.end())))
    }

    pub(super) fn prices(&self, machines: impl IntoIterator<Item = &'model Id<{ Kind::Machine }>>) -> BTreeMap<&'model Id<{ Kind::Machine }>, Option<&'model Price>> {
        let vacant = machines.into_iter().filter(|machine| self.neighbors(machine).next().is_none());
        vacant.filter_map(|machine| Some((machine, self.evidence.machines.get(machine.name())?.cost.as_ref()))).collect()
    }

    fn invocations(&self, machine: &Id<{ Kind::Machine }>, resource: Resource) -> impl Iterator<Item = (&'model Demand, usize)> + Clone {
        self.workloads.requested.values().map(move |demand| (demand, demand.active(machine, resource))).filter(|(_, copies)| *copies > 0)
    }

    pub(super) fn room(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'model Limits, Resource, Option<u64>, bool)> {
        self.evidence.machines.get(machine.name()).into_iter().cartesian_product(Resource::VARIANTS).map(move |(limits, &resource)| {
            let reserved = u64::try_from(required(machine, limits, self.neighbors(machine), resource)).unwrap_or(u64::MAX);
            let proxy = (resource == Resource::Memory && limits.memory_bytes.is_some()).then(|| self.neighbors(machine).map(|(demand, _)| demand.proxy_bytes).max().unwrap_or_default());
            let room = limits.capacity(resource).unwrap_or_default().saturating_sub(reserved).saturating_sub(proxy.unwrap_or_default());
            let active = required(machine, limits, self.invocations(machine, resource), resource);
            (limits, resource, u64::try_from(active).ok().and_then(|busy| room.checked_sub(busy)), proxy == Some(0))
        })
    }

    pub(super) fn candidates(&self, workload: &Address) -> impl Iterator<Item = &'model Id<{ Kind::Machine }>> { self.workloads.get(workload).into_iter().flat_map(|demand| demand.machines.keys()) }

    pub(super) fn reached(&self, edge: &Prerequisite, source: &Id<{ Kind::Machine }>) -> impl Iterator<Item = &'model Id<{ Kind::Machine }>> {
        let available = self.evidence.is_available(source);
        self.candidates(&edge.target).filter(move |target| available && self.evidence.is_available(target) && (source == *target || edge.private && self.paths.is_reachable(source, target)))
    }

    pub(super) fn placed(&self) -> impl Iterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)> {
        self.workloads.requested.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies)))
    }

    pub(super) fn crowded(&self, machine: &Id<{ Kind::Machine }>, demands: &[(&Demand, usize)]) -> impl Iterator<Item = PlacementConflict> {
        let additional = move |resource| demands.iter().copied().filter(move |(demand, _)| demand.active(machine, resource) == 0);
        let short = self.room(machine).filter(move |&(limits, resource, room, proxy)| {
            let added = demands.iter().filter(|_| proxy).map(|(demand, _)| demand.proxy_bytes).max().unwrap_or_default();
            room.is_none_or(|left| required(machine, limits, additional(resource), resource) + u128::from(added) > left.into())
        });
        let resources = short.map(move |(limits, resource, _, proxy)| PlacementConflict::Capacity {
            machine: machine.name().clone(),
            resource,
            needed: amounts(machine, limits, additional(resource), resource, proxy),
            held: amounts(machine, limits, self.neighbors(machine).chain(self.invocations(machine, resource)), resource, resource == Resource::Memory && limits.memory_bytes.is_some()),
            observed: limits.capacity(resource),
            others: Some(limits.occupied_bytes()).filter(|bytes| resource == Resource::Memory && *bytes > 0),
        });
        let site = |demand: &Demand| Site::from(demand.workload.clone()).key("port");
        let claimed = demands.iter().flat_map(move |&(demand, _)| demand.ports.iter().map(move |&port| (port, site(demand))));
        let ports = grouped::<_, _, Vec<_>>(claimed.clone().map(|(port, claim)| (port, [claim])));
        let occupied = ports.into_iter().filter_map(move |(port, claims)| {
            let current = self.neighbors(machine).filter(|(demand, _)| demand.ports.contains(&port)).map(|(demand, _)| site(demand));
            let claims = NEVec::try_from_vec(claims.into_iter().chain(current).chain(self.ports.get(&(machine.clone(), port)).cloned()).collect())?;
            (claims.len() > NonZero::<usize>::MIN).then(|| PlacementConflict::Port { machine: machine.name().clone(), port, claims })
        });
        let limits = self.evidence.machines.get(machine.name());
        let is_taken = move |port| limits.is_some_and(|limits| limits.is_taken(port, |address| address.is_unspecified() || address == Ipv4Addr::LOCALHOST));
        let taken = claimed.filter(move |&(port, _)| is_taken(port)).map(move |(port, claim)| PlacementConflict::Taken { machine: machine.name().clone(), port, claim });
        resources.chain(occupied).chain(taken)
    }

    pub(super) fn charged<'used>(&self, used: impl Iterator<Item = &'used Id<{ Kind::Machine }>> + Clone) -> impl Iterator<Item = PlacementConflict>
    where 'model: 'used {
        self.evidence.quotas.iter().filter_map(move |quota| quota.conflict(quota.required(self.evidence, used.clone().map(Id::name))))
    }

    fn overcommitted(&self, placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> Vec<PlacementConflict> {
        let hosts = by_machine(placed);
        hosts.iter().flat_map(|(machine, demands)| self.crowded(machine, demands)).chain(self.charged(hosts.keys().copied())).collect()
    }

    fn suitable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Result<(), PlacementConflict> {
        let (workload, name) = (&demand.workload, machine.name());
        let reason = match (self.evidence.machines.get(name), self.evidence.retained.get(workload)) {
            (None, _) => "its availability is unobserved".to_owned(),
            (Some(limits), _) if !limits.available => "the machine is unavailable".to_owned(),
            (Some(_), Some(stored)) if stored != name => format!("its retained data is on {stored}"),
            (Some(limits), _) if limits.incompatible.contains(workload) || workload.parent().is_some_and(|parent| limits.incompatible.contains(&parent)) =>
                "the machine cannot meet its runtime requirements".to_owned(),
            (Some(limits), _) if let Some(source) = limits.incompatible.intersection(&demand.requirements).next() => format!("the machine cannot meet the requirements of {source}"),
            (Some(_), _) => return Ok(()),
        };
        Err(PlacementConflict::Unsuitable { workload: workload.clone(), machine: name.clone(), reason })
    }

    fn unreachable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = PlacementConflict> {
        let edges = self.workloads.prerequisites.iter();
        let providers = edges.clone().filter(move |edge| edge.workload == demand.workload).filter_map(move |edge| self.missing(edge, machine));
        let callers = edges.filter(move |edge| edge.target == demand.workload && self.workloads.current.contains_key(&edge.workload));
        let isolated = callers.filter(move |edge| self.candidates(&edge.workload).any(|source| !self.reached(edge, source).any(|target| demand.copies > 1 || target == machine)));
        providers.chain(isolated.map(move |edge| PlacementConflict::Unreachable { workload: demand.workload.clone(), machine: machine.name().clone(), destination: edge.workload.to_string() }))
    }

    fn missing(&self, edge: &Prerequisite, source: &Id<{ Kind::Machine }>) -> Option<PlacementConflict> {
        let destination = || self.workloads.get(&edge.target).map_or_else(|| format!("{} (not running)", edge.target), |_| edge.target.to_string());
        let unreached = || PlacementConflict::Unreachable { workload: edge.workload.clone(), machine: source.name().clone(), destination: destination() };
        self.barred(edge).or_else(|| self.reached(edge, source).next().is_none().then(unreached))
    }

    fn barred(&self, edge: &Prerequisite) -> Option<PlacementConflict> {
        let is_entrance = |machine: &Id<{ Kind::Machine }>, claim: &Site| Address::from(machine) == edge.target && claim.subject != Subject::from(edge.target.clone());
        let is_taken = |machine: &Id<{ Kind::Machine }>, port| self.evidence.machines.get(machine.name()).is_some_and(|limits| limits.is_taken(port, |_| true));
        let ((machine, port), claim) = self.ports.iter().find(|((machine, port), claim)| is_entrance(machine, claim) && is_taken(machine, *port))?;
        Some(PlacementConflict::Taken { machine: machine.name().clone(), port: *port, claim: claim.clone() })
    }

    pub(super) fn misplaced(&self) -> impl Iterator<Item = PlacementConflict> {
        let Workloads { requested, prerequisites, .. } = self.workloads;
        let unsuitable = self.placed().filter_map(move |(demand, machine, _)| self.suitable(demand, machine).err());
        let affected = prerequisites.iter().filter(move |edge| requested.contains_key(&edge.workload) || requested.contains_key(&edge.target));
        let disconnected = affected.flat_map(move |edge| self.workloads.hosts(&edge.workload).filter_map(move |(source, _)| self.missing(edge, source)));
        unsuitable.chain(disconnected)
    }

    fn unready(&self) -> impl Iterator<Item = PlacementConflict> {
        let Workloads { requested, current, prerequisites, .. } = self.workloads;
        let joined = prerequisites.iter().filter(move |edge| edge.is_new && !requested.contains_key(&edge.workload) && current.contains_key(&edge.target));
        joined.flat_map(move |edge| {
            let absent = edge.target.kind() == Kind::Machine && !current.contains_key(&edge.workload);
            let missing = absent.then(|| PlacementConflict::Count { workload: edge.workload.clone(), copies: 1, assigned: 0 });
            missing.into_iter().chain(self.candidates(&edge.workload).filter_map(move |source| self.missing(edge, source)))
        })
    }

    fn conflicts(&self) -> Vec<PlacementConflict> { self.overcommitted(self.placed()).into_iter().chain(self.misplaced()).chain(self.unready()).collect() }

    pub(super) fn admit(&self) -> Result<(), PlanError> { require_empty(self.conflicts()).map_err(PlanError::Conflicts) }

    fn eligible(&self, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, copies: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        self.suitable(demand, machine)?;
        let extra = self.room(machine).filter(|&(_, resource, ..)| demand.active(machine, resource) == 0);
        let fits = extra.filter_map(|(limits, resource, room, proxy)| room?.saturating_sub(u64::from(proxy) * demand.proxy_bytes).checked_div(demand.amount(machine, limits, resource)));
        let most = fits.min().map_or(*copies.end(), |fits| usize::try_from(fits).unwrap_or(usize::MAX).min(*copies.end()));
        let conflict = self.unreachable(demand, machine).next().or_else(|| self.crowded(machine, &[(demand, (*copies.start()).max(1))]).next()).or_else(|| self.charged(iter::once(machine)).next());
        conflict.map_or_else(|| Ok(*copies.start()..=most), Err)
    }

    pub(super) fn choice(&self, demand: &'model Demand) -> Eligible<'model> {
        let (feasible, excluded) = demand.machines.iter().partition_map(|(machine, copies)| match self.eligible(demand, machine, copies) {
            Ok(copies) => Either::Left((machine, copies)),
            Err(conflict) => Either::Right((machine, (*copies.start() > 0, conflict))),
        });
        Eligible { demand, feasible, excluded }
    }

    fn assigned(&self, placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> Workloads {
        let Workloads { requested, current, prerequisites, .. } = self.workloads;
        let hosts = grouped::<_, _, Vec<_>>(placed.into_iter().map(|(demand, machine, copies)| (&demand.workload, [(machine.clone(), copies)])));
        let requested = requested.iter().map(|(workload, demand)| (workload.clone(), demand.clone().assigned(hosts.get(workload).into_iter().flatten().cloned())));
        Workloads { requested: requested.collect(), current: current.clone(), prerequisites: prerequisites.clone(), ..Workloads::default() }
    }

    fn shortages(&self, choices: &[Eligible<'model>], options: &mut SolveOptions) -> Vec<PlacementConflict> {
        let movable = choices.iter().filter(|choice| !choice.is_settled()).map(|choice| choice.demand.workload.clone()).collect();
        let relieved = assign(self, choices, Search::Relaxed, options).ok().map(|(placed, _)| self.assigned(placed));
        let conflicts = relieved.iter().flat_map(|workloads| Model { workloads, ..*self }.conflicts());
        NEVec::try_from_vec(movable).map(PlacementConflict::Joint).into_iter().chain(conflicts).collect()
    }

    pub(super) fn solve(&self, search: Search, options: &mut SolveOptions) -> Result<(Workloads, Option<TerminationReason>), PlanError> {
        let choices = self.workloads.requested.values().map(|demand| self.choice(demand)).collect_vec();
        let certain = choices.iter().flat_map(Eligible::certain).collect_vec();
        require_empty(choices.iter().flat_map(Eligible::refusals).chain(self.overcommitted(certain.iter().copied())).chain(self.unready())).map_err(PlanError::Conflicts)?;
        let settled = choices.iter().all(Eligible::is_settled).then_some((certain, None));
        let solved = settled.map_or_else(|| assign(self, &choices, search, options), Ok);
        let (placed, termination) = solved.map_err(|error| match error {
            PlanError::Solver(microlp::Error::Infeasible) => NEVec::try_from_vec(self.shortages(&choices, options)).map_or(error, PlanError::Conflicts),
            error => error,
        })?;
        let workloads = self.assigned(placed);
        Model { workloads: &workloads, ..*self }.admit()?;
        Ok((workloads, termination))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn required<'demand>(machine: &Id<{ Kind::Machine }>, limits: &Limits, placed: impl IntoIterator<Item = (&'demand Demand, usize)>, resource: Resource) -> u128 {
    placed.into_iter().map(|(demand, copies)| u128::from(demand.amount(machine, limits, resource)) * copies as u128).sum()
}

fn amounts<'demand>(machine: &Id<{ Kind::Machine }>, limits: &Limits, placed: impl Iterator<Item = (&'demand Demand, usize)> + Clone, resource: Resource, proxy: bool) -> BTreeMap<Address, u128> {
    let bytes = proxy.then(|| placed.clone().map(|(demand, _)| demand.proxy_bytes).max()).flatten().filter(|&bytes| bytes > 0);
    let shared = bytes.map(|bytes| (reverse_proxy(Some(machine.name()), |engine| engine).address(), u128::from(bytes)));
    let amounts = placed.map(|(demand, copies)| (demand.workload.clone(), required(machine, limits, [(demand, copies)], resource)));
    amounts.filter(|(_, amount)| *amount > 0).chain(shared).collect()
}

pub(super) fn by_machine<'model>(placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> BTreeMap<&'model Id<{ Kind::Machine }>, Vec<(&'model Demand, usize)>> {
    grouped(placed.into_iter().map(|(demand, machine, copies)| (machine, [(demand, copies)])))
}
