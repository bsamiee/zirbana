use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::{IntoIteratorExt, NonEmptyIterator};
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::reference::{Id, Kind};

use super::evidence::{Compute, Evidence, Limits, Resource};
use super::solver::Program;
use crate::PlanError;
use crate::address::Address;
use crate::errors::{PlacementConflict, none};
use crate::network::Routes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Demand {
    pub workload: Address,
    pub copies: usize,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub compute: Compute = Compute { .. },
    pub port: Option<NonZero<u16>> = None,
}

impl Demand {
    pub(super) fn pinned(workload: Address, machine: &Id<{ Kind::Machine }>) -> Self { Self { workload, copies: 1, machines: BTreeMap::from([(machine.clone(), 1..=1)]), .. } }

    pub(super) fn assigned(self, hosts: impl IntoIterator<Item = (Id<{ Kind::Machine }>, usize)>) -> Self {
        let machines = hosts.into_iter().map(|(machine, copies)| (machine, copies..=copies)).collect::<BTreeMap<_, _>>();
        Self { copies: total(machines.values().map(RangeInclusive::end)), machines, ..self }
    }

    pub(super) fn observed(self, evidence: &Evidence) -> Self { Self { compute: self.compute.reserve(evidence.compute.get(&self.workload).copied().unwrap_or_default()), ..self } }

    pub(super) fn hosts(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, usize)> { self.machines.iter().map(|(machine, copies)| (machine, *copies.start())).filter(|(_, copies)| *copies > 0) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Prerequisite {
    pub workload: Address,
    pub target: Address,
    pub private: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Workloads {
    pub requested: BTreeMap<Address, Demand>,
    pub held: BTreeMap<Address, Demand>,
    pub prerequisites: BTreeSet<Prerequisite>,
}

impl Workloads {
    pub(super) fn get(&self, workload: &Address) -> Option<&Demand> { self.requested.get(workload).or_else(|| self.held.get(workload)) }

    pub(super) fn hosts(&self, workload: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, usize)> { self.get(workload).into_iter().flat_map(Demand::hosts) }

    pub(super) fn machine(&self, workload: &Address) -> Option<Id<{ Kind::Machine }>> { self.hosts(workload).next().map(|(machine, _)| machine.clone()) }

    pub(super) fn demands(&self) -> impl Iterator<Item = &Demand> { self.requested.values().chain(self.held.values()).filter(|demand| !matches!(demand.workload, Address::Machine(_))) }

    pub(super) fn connections(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)> {
        let ends = self.prerequisites.iter().filter(|edge| edge.private).map(|edge| match &edge.target {
            entry @ Address::Machine(_) => (entry, &edge.workload),
            target => (&edge.workload, target),
        });
        ends.flat_map(|(source, target)| self.hosts(source).cartesian_product(self.hosts(target).collect_vec())).map(|((source, _), (target, _))| (source, target))
    }
}

pub(super) struct Eligible<'model> {
    pub(super) demand: &'model Demand,
    pub(super) active: BTreeMap<&'model Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub(super) omitted: Vec<(bool, PlacementConflict)>,
}

impl Eligible<'_> {
    fn total(&self) -> usize { total(self.active.values().map(RangeInclusive::end)) }

    pub(super) fn least(&self, copies: &RangeInclusive<usize>) -> usize { (*copies.start()).max(self.demand.copies.saturating_sub(self.total() - *copies.end())) }

    fn refusals(&self) -> impl Iterator<Item = PlacementConflict> {
        let (copies, assigned) = (self.demand.copies, self.total());
        let count = (assigned < copies).then(|| PlacementConflict::Count { workload: self.demand.workload.clone(), copies, assigned });
        self.omitted.iter().filter(move |(required, _)| *required || assigned < copies).map(|(_, reason)| reason.clone()).chain(count)
    }

    fn forced(&self) -> Option<Demand> {
        let hosts = self.active.iter().map(|(&machine, copies)| (machine.clone(), self.least(copies))).filter(|(_, copies)| *copies > 0);
        let forced = self.demand.clone().assigned(hosts);
        (forced.copies == self.demand.copies).then_some(forced)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Model<'model> {
    pub(super) workloads: &'model Workloads,
    pub(super) evidence: &'model Evidence,
    pub(super) paths: &'model Routes,
    pub(super) provisional: bool,
}

impl<'model> Model<'model> {
    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, target: &Id<{ Kind::Machine }>, private: bool) -> bool {
        self.paths.reachable(source, target, private, self.evidence, self.provisional)
    }

    pub(super) fn neighbors(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'model Demand, usize)> {
        self.workloads.held.values().filter_map(move |demand| Some((demand, *demand.machines.get(machine)?.end())))
    }

    pub(super) fn available(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> Option<u128> {
        let pending = self.provisional && resource == Resource::Disk && limits.disk_bytes.is_none() && self.evidence.pending_disk.contains(machine.name());
        (!pending).then(|| u128::from(limits.capacity(resource).unwrap_or_default()).saturating_sub(required(self.neighbors(machine), resource)))
    }

    pub(super) fn overcommitted(&self, placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> Vec<PlacementConflict> {
        let hosts = grouped::<_, _, Vec<_>>(placed.into_iter().map(|(demand, machine, copies)| (machine, [(demand, copies)])));
        let quotas = self.evidence.quotas.iter().filter_map(|quota| quota.conflict(quota.required(self.evidence, hosts.keys().map(|machine| machine.name()))));
        let machines = hosts.iter().filter_map(|(&machine, demands)| Some((machine, self.evidence.machines.get(machine.name())?, demands)));
        let exceeded = machines.flat_map(|(machine, limits, demands)| {
            let resources = Resource::VARIANTS.iter().filter_map(|&resource| {
                let needed = required(demands.iter().copied(), resource);
                let held = || required(self.neighbors(machine), resource);
                let short = needed > 0 && self.available(machine, limits, resource).is_some_and(|available| needed > available);
                short.then(|| PlacementConflict::Capacity { machine: machine.name().clone(), resource, required: needed, held: held(), observed: limits.capacity(resource) })
            });
            let publishing = demands.iter().map(|&(demand, _)| (demand, true)).chain(self.neighbors(machine).map(|(demand, _)| (demand, false)));
            let ports = grouped::<_, _, Vec<_>>(publishing.filter_map(|(demand, added)| Some((demand.port?, [(&demand.workload, added)]))));
            let occupied = ports.into_iter().filter(|(_, claims)| claims.len() > 1 && claims.iter().any(|(_, added)| *added));
            let occupied = occupied.filter_map(|(port, claims)| {
                Some(PlacementConflict::Port { machine: machine.name().clone(), port, workloads: claims.into_iter().map(|(workload, _)| workload.clone()).try_into_nonempty_iter()?.collect() })
            });
            resources.chain(occupied).collect_vec()
        });
        exceeded.chain(quotas).collect()
    }

    fn suitable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Result<&'model Limits, PlacementConflict> {
        let (workload, name) = (&demand.workload, machine.name());
        let limits = self.evidence.machines.get(name);
        let stored = self.evidence.retained.iter().find(|(instance, stored)| matches!(workload, Address::Instance(held) if held == *instance) && *stored != name);
        let reason = match (limits, stored) {
            (None, _) => "its availability is unobserved".to_owned(),
            (Some(limits), _) if !limits.available => "the machine is unavailable".to_owned(),
            (_, Some((_, stored))) => format!("its retained data is on {stored}"),
            (Some(limits), None) if limits.incompatible.contains(workload) => "its runtime is incompatible".to_owned(),
            (Some(limits), None) => return Ok(limits),
        };
        Err(PlacementConflict::Unsuitable { workload: workload.clone(), machine: name.clone(), reason })
    }

    fn unreachable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = PlacementConflict> {
        let conflict = |destination| PlacementConflict::Unreachable { workload: demand.workload.clone(), machine: machine.name().clone(), destination };
        let edges = self.workloads.prerequisites.iter();
        let providers = edges.clone().filter(|edge| edge.workload == demand.workload).filter_map(move |edge| match self.workloads.get(&edge.target) {
            Some(target) => (!target.machines.keys().any(|target| self.reachable(machine, target, edge.private))).then(|| conflict(edge.target.to_string())),
            None => Some(conflict(format!("{} (not running)", edge.target))),
        });
        let callers = edges.filter(|edge| edge.target == demand.workload).filter_map(|edge| Some((edge, self.workloads.held.get(&edge.workload)?))).filter_map(move |(edge, caller)| {
            let serving = demand.machines.keys().filter(|target| demand.copies > 1 || *target == machine);
            let isolated = caller.hosts().any(|(source, _)| !serving.clone().any(|target| self.reachable(source, target, edge.private)));
            isolated.then(|| conflict(edge.workload.to_string()))
        });
        providers.chain(callers)
    }

    pub(super) fn admit(&self) -> Result<(), PlanError> {
        let placed = self.workloads.requested.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies))).collect_vec();
        let unsuitable = placed.iter().filter_map(|(demand, machine, _)| self.suitable(demand, machine).err());
        let unreachable = placed.iter().flat_map(|(demand, machine, _)| self.unreachable(demand, machine));
        none(unsuitable.chain(self.overcommitted(placed.iter().copied())).chain(unreachable)).map_err(PlanError::Conflicts)
    }

    fn eligible(&self, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, copies: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        let limits = self.suitable(demand, machine)?;
        let fits = Resource::VARIANTS.iter().filter_map(|&resource| self.available(machine, limits, resource)?.checked_div(demand.compute.amount(resource).into()));
        let most = fits.min().map_or(*copies.end(), |fits| usize::try_from(fits).unwrap_or(usize::MAX).min(*copies.end()));
        self.unreachable(demand, machine).chain(self.overcommitted([(demand, machine, (*copies.start()).max(1))])).next().map_or_else(|| Ok(*copies.start()..=most), Err)
    }

    pub(super) fn choice(&self, demand: &'model Demand) -> Eligible<'model> {
        let (active, omitted) = demand.machines.iter().partition_map(|(machine, copies)| match self.eligible(demand, machine, copies) {
            Ok(copies) => Either::Left((machine, copies)),
            Err(conflict) => Either::Right((*copies.start() > 0, conflict)),
        });
        Eligible { demand, active, omitted }
    }

    pub(super) fn solve(&self, options: &mut SolveOptions) -> Result<(Workloads, Option<TerminationReason>), PlanError> {
        let choices = self.workloads.requested.values().map(|demand| self.choice(demand)).collect_vec();
        none(choices.iter().flat_map(Eligible::refusals).chain(self.overcommitted([]))).map_err(PlanError::Conflicts)?;
        let (assigned, termination) = match choices.iter().map(Eligible::forced).collect::<Option<Vec<_>>>() {
            Some(forced) => (forced, None),
            None => Program::new(*self, &choices).solve(options)?,
        };
        let requested = assigned.into_iter().map(|demand| (demand.workload.clone(), demand)).collect();
        let workloads = Workloads { requested, ..self.workloads.clone() };
        Model { workloads: &workloads, ..*self }.admit()?;
        Ok((workloads, termination))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn total<'copies>(copies: impl IntoIterator<Item = &'copies usize>) -> usize { copies.into_iter().copied().fold(0, usize::saturating_add) }

fn required<'demand>(placed: impl IntoIterator<Item = (&'demand Demand, usize)>, resource: Resource) -> u128 {
    placed.into_iter().map(|(demand, copies)| u128::from(demand.compute.amount(resource)).saturating_mul(copies as u128)).fold(0, u128::saturating_add)
}
