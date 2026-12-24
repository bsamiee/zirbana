use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::{IntoIteratorExt, NonEmptyIterator};
use petgraph::unionfind::UnionFind;
use strum::VariantArray;
use zirbana::errors::grouped;
use zirbana::hosting::Move;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};

use super::evidence::{Compute, Evidence, Limits, Resource, Workload};
use crate::PlanError;
use crate::errors::{PlacementConflict, none};
use crate::network::Routes;
use crate::services::{Instance, InstancePlacement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Demand {
    pub workload: Workload,
    pub copies: usize,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub compute: Compute = Compute { .. },
    pub stored_bytes: u64 = 0,
    pub log_bytes: u64 = 0,
    pub port: Option<NonZero<u16>> = None,
    pub ingress: Option<Id<{ Kind::Machine }>> = None,
    pub transfer: Option<Move> = None,
    pub proxied: bool = false,
}

impl Demand {
    pub(super) fn assigned(self, hosts: impl IntoIterator<Item = (Id<{ Kind::Machine }>, NonZero<usize>)>) -> Self {
        let machines = hosts.into_iter().map(|(machine, copies)| (machine, copies.get()..=copies.get())).collect::<BTreeMap<_, _>>();
        Self { copies: machines.values().map(|copies| *copies.end()).fold(0, usize::saturating_add), machines, ..self }
    }

    pub(super) fn hosts(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, NonZero<usize>)> {
        self.machines.iter().filter_map(|(machine, copies)| Some((machine, NonZero::new(*copies.start())?)))
    }

    pub(super) fn observed(self, evidence: &Evidence) -> Self {
        let compute = evidence.compute.get(&self.workload).map_or(self.compute, |&observed| self.compute.reserve(observed));
        Self { compute, stored_bytes: evidence.disk_bytes.get(&self.workload).map_or(self.stored_bytes, |&observed| self.stored_bytes.max(observed)), ..self }
    }

    pub(super) fn amount(&self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.compute.cpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Memory => self.compute.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.compute.gpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Disk => self.stored_bytes.saturating_add(self.log_bytes),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Prerequisite {
    pub workload: Workload,
    pub target: Workload,
    pub connectivity: Connectivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Connectivity {
    Colocated,
    PrivateRoute,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Workloads {
    pub requested: BTreeMap<Workload, Demand>,
    pub held: BTreeMap<Workload, Demand>,
    pub prerequisites: BTreeSet<Prerequisite>,
}

impl Workloads {
    pub(super) fn get(&self, workload: &Workload) -> Option<&Demand> { self.requested.get(workload).or_else(|| self.held.get(workload)) }

    fn constraints(&self) -> impl Iterator<Item = &Prerequisite> { self.prerequisites.iter().filter(|edge| self.requested.contains_key(&edge.workload) || self.requested.contains_key(&edge.target)) }
}

#[derive(Debug)]
pub(super) struct Proxy {
    pub(super) instance: Instance<InstancePlacement>,
    pub(super) demand: Demand,
}

pub(super) struct Eligible<'model> {
    pub(super) active: BTreeMap<&'model Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub(super) omitted: Vec<(bool, PlacementConflict)>,
}

impl Eligible<'_> {
    pub(super) fn total(&self) -> usize { self.active.values().map(|bounds| *bounds.end()).fold(0, usize::saturating_add) }

    pub(super) fn refusals(&self, request: &Demand) -> impl Iterator<Item = PlacementConflict> {
        let (needed, available) = (request.copies, self.total());
        let short = available < needed;
        let count = short.then(|| PlacementConflict::Count { workload: request.workload.clone(), copies: needed, assigned: available });
        self.omitted.iter().filter(move |(required, _)| short || *required).map(|(_, reason)| reason.clone()).chain(count)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Model<'model> {
    pub(super) workloads: &'model Workloads,
    pub(super) evidence: &'model Evidence,
    pub(super) paths: &'model Routes,
    pub(super) proxies: &'model BTreeMap<Id<{ Kind::Machine }>, Proxy>,
    pub(super) provisional: bool,
}

impl<'model> Model<'model> {
    pub(super) fn constraints(&self) -> impl Iterator<Item = &'model Prerequisite> + use<'model> { self.workloads.constraints() }

    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, target: &Id<{ Kind::Machine }>, connectivity: Connectivity) -> bool {
        self.paths.reachable(source, target, connectivity == Connectivity::PrivateRoute, self.evidence, self.provisional)
    }

    pub(super) fn proxy(&self, machine: &Id<{ Kind::Machine }>) -> Option<&'model Demand> {
        self.proxies.get(machine).map(|proxy| &proxy.demand).filter(|demand| !self.workloads.held.contains_key(&demand.workload))
    }

    pub(super) fn measured(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits) -> impl Iterator<Item = Resource> + use<> {
        let pending = self.provisional && limits.disk_bytes.is_none() && self.evidence.pending_disk.contains(machine.name());
        Resource::VARIANTS.iter().copied().filter(move |resource| !(pending && *resource == Resource::Disk))
    }

    pub(super) fn neighbors(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'model Demand, usize)> + Clone {
        self.workloads.held.values().filter_map(move |demand| Some((demand, *demand.machines.get(machine)?.end())))
    }

    pub(super) fn available(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> u64 {
        let held = total(self.neighbors(machine), resource);
        limits.capacity(resource).map_or(0, |capacity| u64::try_from(u128::from(capacity).saturating_sub(held)).unwrap_or_default())
    }

    pub(super) fn host_conflicts<'demand>(
        &self,
        machine: &Id<{ Kind::Machine }>,
        limits: &Limits,
        assigned: impl Iterator<Item = (&'demand Demand, usize)> + Clone,
    ) -> impl Iterator<Item = PlacementConflict>
    where
        'model: 'demand,
    {
        let exceeded = self.measured(machine, limits).filter_map({
            let (assigned, neighbors) = (assigned.clone(), self.neighbors(machine));
            move |resource| {
                let (required, held, observed) = (total(assigned.clone(), resource), total(neighbors.clone(), resource), limits.capacity(resource));
                let exceeds = required > 0 && required.saturating_add(held) > u128::from(observed.unwrap_or_default());
                exceeds.then(|| PlacementConflict::Capacity { machine: machine.name().clone(), resource, required, held, observed })
            }
        });
        let publishing = assigned.map(|(demand, copies)| (demand, copies, true)).chain(self.neighbors(machine).map(|(demand, copies)| (demand, copies, false)));
        let ports = grouped::<_, _, Vec<_>>(publishing.filter(|(_, copies, _)| *copies > 0).filter_map(|(demand, _, added)| Some((demand.port?, [(&demand.workload, added)]))));
        let occupied = ports.into_iter().filter(|(_, claims)| claims.len() > 1 && claims.iter().any(|(_, added)| *added));
        let occupied = occupied.filter_map(|(port, claims)| {
            Some(PlacementConflict::Port { machine: machine.name().clone(), port, workloads: claims.into_iter().map(|(workload, _)| workload.clone()).try_into_nonempty_iter()?.collect() })
        });
        exceeded.chain(occupied)
    }

    fn suitable(&self, demand: &Demand, machine: &Id<{ Kind::Machine }>) -> Result<&'model Limits, PlacementConflict> {
        let (workload, name) = (&demand.workload, machine.name());
        let unsuitable = |reason: String| PlacementConflict::Unsuitable { workload: workload.clone(), machine: name.clone(), reason };
        let limits = self.evidence.machines.get(name).ok_or_else(|| unsuitable("its availability is unobserved".to_owned()))?;
        let retained = match workload {
            Workload::Instance(instance) => self.evidence.retained.get(instance).filter(|&retained| retained != name),
            Workload::Process(_) | Workload::Container(_) | Workload::Daemon(_) => None,
        };
        let entered =
            |ingress: &Id<{ Kind::Machine }>| self.evidence.machines.get(ingress.name()).is_some_and(|observed| observed.available) && self.reachable(ingress, machine, Connectivity::PrivateRoute);
        match (&demand.ingress, retained) {
            _ if !limits.available => Err(unsuitable("the machine is unavailable".to_owned())),
            (Some(ingress), _) if !entered(ingress) => Err(PlacementConflict::Unreachable { workload: workload.clone(), machine: name.clone(), destination: format!("ingress on {}", ingress.name()) }),
            (_, Some(retained)) =>
                Err(unsuitable(demand.transfer.map_or_else(|| format!("its retained data is on {retained}"), |method| format!("the declared {method} transfer from {retained} is unavailable")))),
            _ if limits.incompatible.contains(workload) => Err(unsuitable("its runtime is incompatible".to_owned())),
            _ => Ok(limits),
        }
    }

    pub(super) fn admit(&self, assigned: &BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>) -> Result<(), PlanError> {
        let placed = self.workloads.requested.values().filter_map(|demand| Some((demand, assigned.get(&demand.workload)?)));
        let mut hosts = grouped::<_, _, Vec<_>>(placed.flat_map(|(demand, machines)| machines.iter().map(move |(machine, copies)| (machine, [(demand, copies.get())]))));
        hosts.iter_mut().for_each(|(machine, demands)| {
            let proxied = demands.iter().any(|(demand, _)| demand.proxied);
            demands.extend(self.proxy(machine).filter(|_| proxied).map(|proxy| (proxy, 1)));
        });
        let quotas = self.evidence.quotas.iter().filter_map(|quota| {
            let used = hosts.keys().filter(|id| !self.evidence.allocating.contains(id.name())).filter_map(|id| quota.by_machine.get(id.name())).map(|&charge| u128::from(charge));
            quota.conflict(used.fold(quota.fixed(self.evidence), u128::saturating_add))
        });
        let faults = hosts.iter().flat_map(|(machine, demands)| {
            let unsuitable = demands.iter().filter_map(|(demand, _)| self.suitable(demand, machine).err());
            let limits = self.evidence.machines.get(machine.name()).into_iter();
            unsuitable.chain(limits.flat_map(|limits| self.host_conflicts(machine, limits, demands.iter().copied()))).collect_vec()
        });
        let at = |workload: &Workload| assigned.get(workload).into_iter().flat_map(BTreeMap::keys);
        let unreachable = self.constraints().flat_map(|edge| {
            at(&edge.workload).filter(move |source| !at(&edge.target).any(|target| self.reachable(source, target, edge.connectivity))).map(|source| PlacementConflict::Unreachable {
                workload: edge.workload.clone(),
                machine: source.name().clone(),
                destination: edge.target.to_string(),
            })
        });
        none(faults.chain(unreachable).chain(quotas)).map_err(PlanError::Conflicts)
    }

    fn eligible(&self, request: &Demand, machine: &Id<{ Kind::Machine }>, bounds: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        let limits = self.suitable(request, machine)?;
        let proxy = self.proxy(machine).filter(|_| request.proxied);
        proxy.map(|proxy| self.suitable(proxy, machine)).transpose()?;
        let occupied = request.port.is_some_and(|port| self.neighbors(machine).any(|(neighbor, _)| neighbor.port == Some(port)));
        let fits = self.measured(machine, limits).filter_map(|resource| {
            let left = self.available(machine, limits, resource).checked_sub(proxy.map_or(0, |proxy| proxy.amount(resource)));
            left.map_or(Some(0), |left| left.checked_div(request.amount(resource)))
        });
        let maximum = fits.chain(occupied.then_some(0)).min().map_or(*bounds.end(), |copies| usize::try_from(copies).unwrap_or(usize::MAX).min(*bounds.end()));
        let minimum = (*bounds.start()).max(1);
        (maximum >= minimum).then(|| *bounds.start()..=maximum).ok_or_else(|| {
            let assigned = iter::once((request, minimum)).chain(proxy.map(|proxy| (proxy, 1)));
            self.host_conflicts(machine, limits, assigned).next().unwrap_or_else(|| PlacementConflict::Count { workload: request.workload.clone(), copies: request.copies, assigned: maximum })
        })
    }

    pub(super) fn solve(&self, mut options: SolveOptions) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), PlanError> {
        none(self.evidence.quotas.iter().filter_map(|quota| quota.conflict(quota.fixed(self.evidence)))).map_err(PlanError::Conflicts)?;
        let requested = &self.workloads.requested;
        let position = |workload| requested.keys().position(|held| held == workload);
        let machines = requested.values().flat_map(|demand| demand.machines.keys()).unique().enumerate().map(|(index, machine)| (machine.name(), requested.len() + index)).collect::<BTreeMap<_, _>>();
        let mut groups = UnionFind::new(requested.len() + machines.len() + self.evidence.quotas.len());
        let hosted = requested
            .values()
            .enumerate()
            .flat_map(|(index, demand)| demand.machines.keys().map(move |machine| (index, machine.name())))
            .filter_map(|(index, machine)| Some((index, *machines.get(machine)?)));
        let linked = self.constraints().filter_map(|edge| position(&edge.workload).zip(position(&edge.target)));
        let charged = self.evidence.quotas.iter().zip(requested.len() + machines.len()..).flat_map(|(quota, index)| {
            quota.by_machine.keys().filter(|machine| !self.evidence.allocating.contains(*machine)).filter_map(|machine| machines.get(machine)).map(move |&machine| (index, machine))
        });
        hosted.chain(linked).chain(charged).for_each(|(left, right)| _ = groups.union(left, right));
        let components = grouped::<_, _, BTreeSet<_>>(groups.into_labeling().into_iter().zip(requested.values().map(|demand| [&demand.workload])));
        let (placed, refused): (Vec<_>, Vec<_>) = components.into_values().map(|workloads| self.solve_component(&workloads, &mut options)).partition_result();
        let refused = refused.into_iter().map(|error| match error {
            PlanError::Conflicts(found) => Ok(found),
            error => Err(error),
        });
        none(refused.collect::<Result<Vec<_>, _>>()?.into_iter().flatten()).map_err(PlanError::Conflicts)?;
        let termination = placed.iter().find_map(|(_, stop)| *stop);
        Ok((placed.into_iter().flat_map(|(assignments, _)| assignments).collect(), termination))
    }

    pub(super) fn eligible_component(&self, component: &BTreeSet<&'model Workload>) -> BTreeMap<&'model Workload, Eligible<'model>> {
        let edges = self.constraints().filter(|edge| component.contains(&edge.workload) || component.contains(&edge.target)).collect_vec();
        let neighbors = edges.iter().flat_map(|edge| [&edge.workload, &edge.target]).filter_map(|workload| self.workloads.held.get(workload));
        let neighbors = neighbors.map(|demand| (&demand.workload, Eligible { active: demand.machines.iter().map(|(machine, bounds)| (machine, bounds.clone())).collect(), omitted: Vec::new() }));
        let requested = component.iter().filter_map(|workload| self.workloads.requested.get(*workload)).map(|request| {
            let (active, omitted) = request.machines.iter().partition_map(|(machine, bounds)| match self.eligible(request, machine, bounds) {
                Ok(bounds) => Either::Left((machine, bounds)),
                Err(conflict) => Either::Right((*bounds.start() > 0, conflict)),
            });
            (&request.workload, Eligible { active, omitted })
        });
        let mut choices = requested.chain(neighbors).collect::<BTreeMap<_, _>>();
        while let Some(blocked) = self.blocked(&edges, &choices).try_into_nonempty_iter() {
            for ((workload, machine), destinations) in blocked {
                if let Some(eligible) = choices.get_mut(workload)
                    && let Some(bounds) = eligible.active.remove(machine)
                {
                    eligible.omitted.extend(destinations.into_iter().map(|destination| {
                        (*bounds.start() > 0, PlacementConflict::Unreachable { workload: workload.clone(), machine: machine.name().clone(), destination: destination.to_string() })
                    }));
                }
            }
        }
        choices
    }

    fn blocked(
        &self,
        edges: &[&'model Prerequisite],
        choices: &BTreeMap<&'model Workload, Eligible<'model>>,
    ) -> BTreeMap<(&'model Workload, &'model Id<{ Kind::Machine }>), BTreeSet<&'model Workload>> {
        let related = edges.iter().filter_map(|edge| Some((*edge, choices.get(&edge.workload)?, choices.get(&edge.target)?)));
        let blocked = related.flat_map(|(edge, sources, targets)| {
            let forwards =
                sources.active.keys().filter(|source| !targets.active.keys().any(|target| self.reachable(source, target, edge.connectivity))).map(|&source| ((&edge.workload, source), [&edge.target]));
            let copies = |workload| self.workloads.get(workload).map_or(0, |demand| demand.copies);
            let (single, needed, total) = (copies(&edge.target) == 1, copies(&edge.workload), sources.total());
            let certain = sources.active.iter().filter(|(_, bounds)| *bounds.start() > 0 || total - *bounds.end() < needed).map(|(source, _)| *source).collect_vec();
            let backwards = targets
                .active
                .keys()
                .filter(|target| single && certain.iter().any(|source| !self.reachable(source, target, edge.connectivity)))
                .map(|&target| ((&edge.target, target), [&edge.workload]));
            forwards.chain(backwards).collect_vec()
        });
        grouped(blocked)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn total<'demand>(assigned: impl Iterator<Item = (&'demand Demand, usize)>, resource: Resource) -> u128 {
    assigned.map(|(demand, copies)| u128::from(demand.amount(resource)).saturating_mul(copies as u128)).fold(0, u128::saturating_add)
}
