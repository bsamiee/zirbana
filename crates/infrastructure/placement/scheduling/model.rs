use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::NEVec;
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind};

use super::evidence::{Evidence, Limits, Quota, Resource};
use super::solver::{Program, Search};
use super::workloads::{Demand, Prerequisite, Workloads};
use crate::PlanError;
use crate::errors::{PlacementConflict, none};
use crate::network::Routes;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Eligible<'model> {
    pub(super) demand: &'model Demand,
    pub(super) active: BTreeMap<&'model Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub(super) omitted: BTreeMap<&'model Id<{ Kind::Machine }>, (bool, PlacementConflict)>,
}

impl<'model> Eligible<'model> {
    fn total(&self) -> usize { self.active.values().map(RangeInclusive::end).sum() }

    pub(super) fn least(&self, machine: &Id<{ Kind::Machine }>, copies: &RangeInclusive<usize>) -> usize {
        let declared = self.demand.machines.get(machine).map_or(0, |declared| *declared.end());
        (self.demand.copies + copies.end()).saturating_sub(self.total()).min(declared).max(*copies.start())
    }

    fn certain(&self) -> impl Iterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)> {
        self.active.iter().map(|(&machine, copies)| (self.demand, machine, self.least(machine, copies))).filter(|(.., copies)| *copies > 0)
    }

    fn is_settled(&self) -> bool { self.certain().map(|(.., copies)| copies).sum::<usize>() == self.demand.copies }

    fn refusals(&self) -> impl Iterator<Item = PlacementConflict> {
        let (copies, assigned) = (self.demand.copies, self.total());
        let count = (assigned < copies).then(|| PlacementConflict::Count { workload: self.demand.workload.clone(), copies, assigned });
        self.omitted.values().filter(move |(required, _)| *required || assigned < copies).map(|(_, reason)| reason.clone()).chain(count)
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
    pub(super) fn neighbors(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'model Demand, usize)> {
        self.workloads.held.values().filter_map(move |demand| Some((demand, *demand.machines.get(machine)?.end())))
    }

    pub(super) fn quotas(&self) -> impl Iterator<Item = &'model Quota> { self.evidence.quotas.iter().sorted_by_key(|quota| (&quota.scope, &quota.name)) }

    pub(super) fn available(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> Option<u64> {
        let pending = self.provisional && resource == Resource::Disk && limits.disk_bytes.is_none() && self.evidence.pending_disk.contains(machine.name());
        let held = || u64::try_from(required(self.neighbors(machine), resource)).unwrap_or(u64::MAX);
        (!pending).then(|| limits.capacity(resource).unwrap_or_default().saturating_sub(held()))
    }

    pub(super) fn reaches(&self, edge: &'model Prerequisite) -> impl Iterator<Item = (&'model Id<{ Kind::Machine }>, Vec<&'model Id<{ Kind::Machine }>>)> {
        let Self { workloads, paths, .. } = *self;
        let sources = workloads.get(&edge.workload).into_iter().flat_map(|demand| demand.machines.keys());
        sources.map(move |source| {
            let targets = workloads.get(&edge.target).into_iter().flat_map(|demand| demand.machines.keys());
            (source, targets.filter(|target| source == *target || edge.private && paths.reachable(source, target)).collect())
        })
    }

    pub(super) fn crowded(&self, machine: &'model Id<{ Kind::Machine }>, demands: &[(&'model Demand, usize)]) -> impl Iterator<Item = PlacementConflict> {
        let limits = self.evidence.machines.get(machine.name());
        let resources = Resource::VARIANTS.iter().filter_map(move |&resource| {
            let limits = limits?;
            let short = self.available(machine, limits, resource).is_some_and(|available| required(demands.iter().copied(), resource) > u128::from(available));
            let (needed, held) = short.then(|| (amounts(demands.iter().copied(), resource), amounts(self.neighbors(machine), resource)))?;
            Some(PlacementConflict::Capacity { machine: machine.name().clone(), resource, needed, held, observed: limits.capacity(resource) })
        });
        let ports = grouped::<_, _, Vec<_>>(demands.iter().flat_map(|&(demand, _)| demand.ports.iter().map(move |&port| (port, [&demand.workload]))));
        let occupied = ports.into_iter().filter_map(move |(port, claims)| {
            let held = self.neighbors(machine).filter(|(demand, _)| demand.ports.contains(&port)).map(|(demand, _)| &demand.workload);
            let workloads = NEVec::try_from_vec(claims.into_iter().chain(held).cloned().collect())?;
            (workloads.len() > NonZero::<usize>::MIN).then(|| PlacementConflict::Port { machine: machine.name().clone(), port, workloads })
        });
        resources.chain(occupied)
    }

    pub(super) fn charged<'used>(&self, used: impl Iterator<Item = &'used Id<{ Kind::Machine }>> + Clone) -> impl Iterator<Item = PlacementConflict>
    where 'model: 'used {
        self.quotas().filter_map(move |quota| quota.conflict(quota.required(self.evidence, used.clone().map(Id::name))))
    }

    fn overcommitted(&self, placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> Vec<PlacementConflict> {
        let hosts = grouped::<_, _, Vec<_>>(placed.into_iter().map(|(demand, machine, copies)| (machine, [(demand, copies)])));
        hosts.iter().flat_map(|(&machine, demands)| self.crowded(machine, demands)).chain(self.charged(hosts.keys().copied())).collect()
    }

    fn suitable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Result<&'model Limits, PlacementConflict> {
        let (workload, name) = (&demand.workload, machine.name());
        let reason = match (self.evidence.machines.get(name), self.evidence.retained.get(workload)) {
            (None, _) => "its availability is unobserved".to_owned(),
            (Some(limits), _) if !limits.available => "the machine is unavailable".to_owned(),
            (Some(_), Some(stored)) if stored != name => format!("its retained data is on {stored}"),
            (Some(limits), _) if limits.incompatible.contains(workload) => "its runtime is incompatible".to_owned(),
            (Some(limits), _) => return Ok(limits),
        };
        Err(PlacementConflict::Unsuitable { workload: workload.clone(), machine: name.clone(), reason })
    }

    fn unreachable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = PlacementConflict> {
        let conflict = move |destination| PlacementConflict::Unreachable { workload: demand.workload.clone(), machine: machine.name().clone(), destination };
        let edges = self.workloads.prerequisites.iter();
        let needed = edges.clone().filter(move |edge| edge.workload == demand.workload && self.reaches(edge).any(|(source, reached)| source == machine && reached.is_empty()));
        let providers = needed.map(move |edge| conflict(self.workloads.get(&edge.target).map_or_else(|| format!("{} (not running)", edge.target), |_| edge.target.to_string())));
        let callers = edges.filter(move |edge| edge.target == demand.workload && self.workloads.held.contains_key(&edge.workload));
        let isolated = callers.filter(move |edge| self.reaches(edge).any(|(_, reached)| !reached.into_iter().any(|target| demand.copies > 1 || target == machine)));
        providers.chain(isolated.map(move |edge| conflict(edge.workload.to_string())))
    }

    pub(super) fn misplaced(&self) -> Vec<PlacementConflict> {
        let placed = self.workloads.requested.values().flat_map(|demand| demand.hosts().map(move |(machine, _)| (demand, machine))).collect_vec();
        let unsuitable = placed.iter().filter_map(|(demand, machine)| self.suitable(demand, machine).err());
        unsuitable.chain(placed.iter().flat_map(|(demand, machine)| self.unreachable(demand, machine))).collect()
    }

    fn conflicts(&self) -> Vec<PlacementConflict> {
        let placed = self.workloads.requested.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies)));
        self.overcommitted(placed).into_iter().chain(self.misplaced()).collect()
    }

    pub(super) fn admit(&self) -> Result<(), PlanError> { none(self.conflicts()).map_err(PlanError::Conflicts) }

    fn eligible(&self, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, copies: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        let limits = self.suitable(demand, machine)?;
        let fits = Resource::VARIANTS.iter().filter_map(|&resource| self.available(machine, limits, resource)?.checked_div(demand.compute.amount(resource)));
        let most = fits.min().map_or(*copies.end(), |fits| usize::try_from(fits).unwrap_or(usize::MAX).min(*copies.end()));
        self.unreachable(demand, machine).chain(self.overcommitted([(demand, machine, (*copies.start()).max(1))])).next().map_or_else(|| Ok(*copies.start()..=most), Err)
    }

    pub(super) fn choice(&self, demand: &'model Demand) -> Eligible<'model> {
        let (active, omitted) = demand.machines.iter().partition_map(|(machine, copies)| match self.eligible(demand, machine, copies) {
            Ok(copies) => Either::Left((machine, copies)),
            Err(conflict) => Either::Right((machine, (*copies.start() > 0, conflict))),
        });
        Eligible { demand, active, omitted }
    }

    fn assigned(&self, placed: impl IntoIterator<Item = (&'model Demand, &'model Id<{ Kind::Machine }>, usize)>) -> Workloads {
        let hosts = grouped::<_, _, Vec<_>>(placed.into_iter().map(|(demand, machine, copies)| (&demand.workload, [(machine.clone(), copies)])));
        let requested = self.workloads.requested.iter().map(|(workload, demand)| (workload.clone(), demand.clone().assigned(hosts.get(workload).into_iter().flatten().cloned())));
        Workloads { requested: requested.collect(), ..self.workloads.clone() }
    }

    fn shortages(&self, choices: &[Eligible<'model>], options: &mut SolveOptions) -> Vec<PlacementConflict> {
        let movable = choices.iter().filter(|choice| !choice.is_settled()).map(|choice| choice.demand.workload.clone()).collect();
        let relieved = Program::new(*self, choices, Search::Nearest).solve(options).ok().map(|(placed, _)| self.assigned(placed));
        let found = relieved.iter().flat_map(|workloads| Model { workloads, ..*self }.conflicts());
        NEVec::try_from_vec(movable).map(PlacementConflict::Joint).into_iter().chain(found).collect()
    }

    pub(super) fn solve(&self, search: Search, options: &mut SolveOptions) -> Result<(Workloads, Option<TerminationReason>), PlanError> {
        let choices = self.workloads.requested.values().map(|demand| self.choice(demand)).collect_vec();
        let certain = choices.iter().flat_map(Eligible::certain).collect_vec();
        none(choices.iter().flat_map(Eligible::refusals).chain(self.overcommitted(certain.iter().copied()))).map_err(PlanError::Conflicts)?;
        let settled = choices.iter().all(Eligible::is_settled).then_some((certain, None));
        let solved = settled.map_or_else(|| Program::new(*self, &choices, search).solve(options), Ok);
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

fn required<'demand>(placed: impl IntoIterator<Item = (&'demand Demand, usize)>, resource: Resource) -> u128 {
    placed.into_iter().map(|(demand, copies)| u128::from(demand.compute.amount(resource)) * copies as u128).sum()
}

fn amounts<'demand>(placed: impl IntoIterator<Item = (&'demand Demand, usize)>, resource: Resource) -> BTreeMap<Address, u128> {
    let amounts = placed.into_iter().map(|(demand, copies)| (demand.workload.clone(), required([(demand, copies)], resource)));
    amounts.filter(|(_, amount)| *amount > 0).collect()
}
