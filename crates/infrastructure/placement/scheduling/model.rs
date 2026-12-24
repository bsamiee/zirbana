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

    pub(super) fn observed(self, evidence: &Evidence) -> Self { Self { compute: self.compute.reserve(evidence.compute.get(&self.workload).copied().unwrap_or_default()), ..self } }

    pub(super) fn assigned(self, hosts: impl IntoIterator<Item = (Id<{ Kind::Machine }>, usize)>) -> Self {
        let machines = hosts.into_iter().map(|(machine, copies)| (machine, copies..=copies)).collect::<BTreeMap<_, _>>();
        Self { copies: total(machines.values().map(RangeInclusive::end)), machines, ..self }
    }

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

    pub(super) fn connections(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)> {
        let ends = self.prerequisites.iter().filter(|edge| edge.private).map(|edge| match &edge.target {
            entry @ Address::Machine(_) => (entry, &edge.workload),
            target => (&edge.workload, target),
        });
        ends.flat_map(|(source, target)| self.hosts(source).cartesian_product(self.hosts(target).collect_vec())).map(|((source, _), (target, _))| (source, target))
    }

    pub(super) fn demands(&self) -> impl Iterator<Item = &Demand> { self.requested.values().chain(self.held.values()).filter(|demand| !matches!(demand.workload, Address::Machine(_))) }

    pub(super) fn constraints(&self) -> impl Iterator<Item = &Prerequisite> {
        self.prerequisites.iter().filter(|edge| self.get(&edge.workload).is_some() && (self.requested.contains_key(&edge.workload) || self.requested.contains_key(&edge.target)))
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
        let fills = self.total() == self.demand.copies;
        let least = total(self.active.values().map(RangeInclusive::start)) == self.demand.copies;
        let hosts = self.active.iter().map(|(&machine, copies)| (machine.clone(), if fills { *copies.end() } else { *copies.start() }));
        (fills || least).then(|| self.demand.clone().assigned(hosts.filter(|(_, copies)| *copies > 0)))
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
                let short = needed > 0 && self.available(machine, limits, resource).is_some_and(|available| needed > available);
                let conflict = || PlacementConflict::Capacity {
                    machine: machine.name().clone(),
                    resource,
                    required: needed,
                    held: required(self.neighbors(machine), resource),
                    observed: limits.capacity(resource),
                };
                short.then(conflict)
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

    fn suitable(&self, workload: &Address, machine: &Id<{ Kind::Machine }>) -> Result<&'model Limits, PlacementConflict> {
        let limits = self.evidence.machines.get(machine.name());
        let stored = match workload {
            Address::Instance(instance) => self.evidence.retained.get(instance).filter(|&stored| stored != machine.name()),
            _ => None,
        };
        let reason = match (limits, stored) {
            (None, _) => "its availability is unobserved".to_owned(),
            (Some(limits), _) if !limits.available => "the machine is unavailable".to_owned(),
            (_, Some(stored)) => format!("its retained data is on {stored}"),
            (Some(limits), None) if limits.incompatible.contains(workload) => "its runtime is incompatible".to_owned(),
            (Some(limits), None) => return Ok(limits),
        };
        Err(PlacementConflict::Unsuitable { workload: workload.clone(), machine: machine.name().clone(), reason })
    }

    pub(super) fn admit(&self) -> Result<(), PlanError> {
        let placed = self.workloads.requested.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies))).collect_vec();
        let unsuitable = placed.iter().filter_map(|(demand, machine, _)| self.suitable(&demand.workload, machine).err());
        let unreachable = self.workloads.constraints().flat_map(|edge| {
            let stranded = self.workloads.hosts(&edge.workload).filter(|(source, _)| !self.workloads.hosts(&edge.target).any(|(target, _)| self.reachable(source, target, edge.private)));
            stranded.map(|(source, _)| self.unreachable(edge, source))
        });
        none(unsuitable.chain(self.overcommitted(placed.iter().copied())).chain(unreachable)).map_err(PlanError::Conflicts)
    }

    fn unreachable(&self, edge: &Prerequisite, source: &Id<{ Kind::Machine }>) -> PlacementConflict {
        let stopped = if self.workloads.get(&edge.target).is_none() { " (not running)" } else { "" };
        PlacementConflict::Unreachable { workload: edge.workload.clone(), machine: source.name().clone(), destination: format!("{}{stopped}", edge.target) }
    }

    fn eligible(&self, demand: &'model Demand, machine: &'model Id<{ Kind::Machine }>, copies: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        let limits = self.suitable(&demand.workload, machine)?;
        let fits = Resource::VARIANTS.iter().filter_map(|&resource| self.available(machine, limits, resource)?.checked_div(demand.compute.amount(resource).into()));
        let most = fits.min().map_or(*copies.end(), |fits| usize::try_from(fits).unwrap_or(usize::MAX).min(*copies.end()));
        self.overcommitted([(demand, machine, (*copies.start()).max(1))]).into_iter().next().map_or_else(|| Ok(*copies.start()..=most), Err)
    }

    pub(super) fn choices(&self) -> BTreeMap<&'model Address, Eligible<'model>> {
        let requested = self.workloads.requested.values().map(|demand| {
            let (active, omitted) = demand.machines.iter().partition_map(|(machine, copies)| match self.eligible(demand, machine, copies) {
                Ok(copies) => Either::Left((machine, copies)),
                Err(conflict) => Either::Right((*copies.start() > 0, conflict)),
            });
            Eligible { demand, active, omitted }
        });
        let held = self.workloads.held.values().map(|demand| Eligible { demand, active: demand.machines.iter().map(|(machine, copies)| (machine, copies.clone())).collect(), omitted: Vec::new() });
        let mut choices = requested.chain(held).map(|eligible| (&eligible.demand.workload, eligible)).collect();
        while let Some(blocked) = self.blocked(&choices).try_into_nonempty_iter() {
            for ((workload, machine), conflicts) in blocked {
                if let Some(eligible) = choices.get_mut(workload)
                    && let Some(copies) = eligible.active.remove(machine)
                {
                    eligible.omitted.extend(conflicts.into_iter().map(|conflict| (*copies.start() > 0, conflict)));
                }
            }
        }
        choices
    }

    fn blocked(&self, choices: &BTreeMap<&'model Address, Eligible<'model>>) -> BTreeMap<(&'model Address, &'model Id<{ Kind::Machine }>), Vec<PlacementConflict>> {
        let blocked = self.workloads.constraints().flat_map(|edge| {
            let (callers, providers) = (choices.get(&edge.workload), choices.get(&edge.target));
            let hosts = |side: Option<&Eligible<'model>>| side.into_iter().flat_map(|side| side.active.keys().copied()).collect_vec();
            let certain = callers.into_iter().flat_map(|side| side.active.iter().filter(|(_, copies)| side.least(copies) > 0).map(|(machine, _)| *machine)).collect_vec();
            let (provided, single) = (hosts(providers), providers.is_some_and(|side| side.demand.copies == 1));
            let reaches = |source: &Id<{ Kind::Machine }>, target: &Id<{ Kind::Machine }>| self.reachable(source, target, edge.private);
            let refused = |target: &Id<{ Kind::Machine }>| PlacementConflict::Unreachable { workload: edge.target.clone(), machine: target.name().clone(), destination: edge.workload.to_string() };
            let forwards = hosts(callers).into_iter().filter(|source| !provided.iter().any(|target| reaches(source, target)));
            let forwards = forwards.map(|source| ((&edge.workload, source), [self.unreachable(edge, source)])).collect_vec();
            let backwards = provided.iter().filter(|target| single && certain.iter().any(|source| !reaches(source, target)));
            forwards.into_iter().chain(backwards.map(|target| ((&edge.target, *target), [refused(target)])).collect_vec())
        });
        grouped(blocked)
    }

    pub(super) fn solve(&self, options: &mut SolveOptions) -> Result<(Workloads, Option<TerminationReason>), PlanError> {
        let choices = self.choices();
        none(choices.values().flat_map(Eligible::refusals).chain(self.overcommitted([]))).map_err(PlanError::Conflicts)?;
        let requested = choices.values().filter(|eligible| self.workloads.requested.contains_key(&eligible.demand.workload));
        let components = requested.map(|eligible| (self.entangled(eligible), vec![eligible])).fold(Vec::<(BTreeSet<_>, Vec<_>)>::new(), |components, component| {
            let (joined, apart): (Vec<_>, Vec<_>) = components.into_iter().partition(|(held, _)| !held.is_disjoint(&component.0));
            let merged = joined.into_iter().fold(component, |(keys, members), (held, others)| (&keys | &held, [members, others].concat()));
            apart.into_iter().chain([merged]).collect()
        });
        let solved = components.into_iter().map(|(_, members)| match members.iter().map(|eligible| eligible.forced()).collect::<Option<Vec<_>>>() {
            Some(forced) => Ok((forced, None)),
            None => Program::new(*self, &members).solve(options),
        });
        let solved = solved.collect::<Result<Vec<_>, _>>()?;
        let termination = solved.iter().find_map(|(_, stop)| *stop);
        let assigned = solved.into_iter().flat_map(|(demands, _)| demands).map(|demand| (demand.workload.clone(), demand));
        let workloads = Workloads { requested: assigned.collect(), ..self.workloads.clone() };
        Model { workloads: &workloads, ..*self }.admit()?;
        Ok((workloads, termination))
    }

    fn entangled(&self, eligible: &Eligible<'model>) -> BTreeSet<Address> {
        let charged = self.evidence.quotas.iter().filter(|quota| eligible.active.keys().any(|machine| quota.by_machine.contains_key(machine.name())));
        let charged = charged.flat_map(|quota| quota.by_machine.keys()).filter_map(|machine| Id::<{ Kind::Machine }>::try_from(machine.clone()).ok()).map(Address::from);
        let edges = self.workloads.constraints().filter(|edge| edge.workload == eligible.demand.workload || edge.target == eligible.demand.workload);
        let partners = edges.flat_map(|edge| [&edge.workload, &edge.target]).filter(|partner| self.workloads.requested.contains_key(*partner)).cloned();
        eligible.active.keys().map(|&machine| Address::from(machine)).chain(charged).chain(partners).chain([eligible.demand.workload.clone()]).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn total<'copies>(copies: impl IntoIterator<Item = &'copies usize>) -> usize { copies.into_iter().copied().fold(0, usize::saturating_add) }

fn required<'demand>(placed: impl IntoIterator<Item = (&'demand Demand, usize)>, resource: Resource) -> u128 {
    placed.into_iter().map(|(demand, copies)| u128::from(demand.compute.amount(resource)).saturating_mul(copies as u128)).fold(0, u128::saturating_add)
}
