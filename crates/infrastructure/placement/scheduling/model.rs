use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::NEVec;
use petgraph::unionfind::UnionFind;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};
use zirbana::service::Move;

use super::evidence::{Compute, Evidence, Limits, Resource, Workload};
use super::{Connectivity, Prerequisite};
use crate::PlanError;
use crate::errors::{PlacementConflict, conflicts};
use crate::network::Routes;
use crate::services::{Instance, InstancePlacement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Demand {
    pub(super) workload: Workload,
    pub(super) copies: usize,
    pub(super) machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub(super) compute: Compute,
    pub(super) disk: u64,
    pub(super) port: Option<NonZero<u16>>,
    pub(super) ingress: Option<Id<{ Kind::Machine }>>,
    pub(super) transfer: Option<Move>,
    pub(super) proxy: bool,
}

impl Demand {
    pub(super) fn demand(&self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.compute.cpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Memory => self.compute.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.compute.gpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Disk => self.disk,
        }
    }

    fn suitable<'evidence>(&self, machine: &Id<{ Kind::Machine }>, evidence: &'evidence Evidence, paths: &Routes, provisional: bool) -> Result<&'evidence Limits, PlacementConflict> {
        let (workload, name) = (&self.workload, machine.name());
        let unsuitable = |reason: String| PlacementConflict::Unsuitable { workload: workload.clone(), machine: name.clone(), reason };
        let limits = evidence.machines.get(name).ok_or_else(|| unsuitable("its availability is unobserved".to_owned()))?;
        let retained = match workload {
            Workload::Instance(instance) => evidence.retained.get(instance).filter(|&retained| retained != name),
            Workload::Process(_) | Workload::Container(_) | Workload::Daemon(_) => None,
        };
        match (&self.ingress, retained) {
            _ if !limits.available => Err(unsuitable("the machine is unavailable".to_owned())),
            (Some(ingress), _) if !evidence.machines.get(ingress.name()).is_some_and(|observed| observed.available) || !paths.reachable(ingress, machine, true, evidence, provisional) =>
                Err(PlacementConflict::Unreachable { workload: workload.clone(), machine: name.clone(), destination: format!("ingress on {}", ingress.name()) }),
            (_, Some(retained)) =>
                Err(unsuitable(self.transfer.map_or_else(|| format!("its retained data is on {retained}"), |method| format!("the declared {method} transfer from {retained} is unavailable")))),
            _ if limits.incompatible.contains(workload) => Err(unsuitable("its runtime is incompatible".to_owned())),
            _ => Ok(limits),
        }
    }
}

#[derive(Debug)]
pub(super) struct Proxy {
    pub(super) instance: Instance<InstancePlacement>,
    pub(super) demand: Demand,
}

pub(super) struct Eligible<'model> {
    pub(super) active: BTreeMap<&'model Id<{ Kind::Machine }>, (RangeInclusive<usize>, &'model Limits)>,
    pub(super) omitted: Vec<(bool, PlacementConflict)>,
}

impl Eligible<'_> {
    pub(super) fn total(&self) -> usize { self.active.values().map(|(bounds, _)| *bounds.end()).fold(0, usize::saturating_add) }

    pub(super) fn refusals(&self, needed: usize, workload: &Workload) -> impl Iterator<Item = PlacementConflict> {
        let available = self.total();
        let short = available < needed;
        self.omitted.iter().filter(move |(required, _)| short || *required).map(|(_, reason)| reason.clone()).chain(short.then(|| PlacementConflict::Count {
            workload: workload.clone(),
            copies: needed,
            assigned: available,
        }))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Model<'model> {
    pub(super) requests: &'model BTreeMap<Workload, Demand>,
    pub(super) dependencies: &'model BTreeSet<Prerequisite>,
    pub(super) evidence: &'model Evidence,
    pub(super) paths: &'model Routes,
    pub(super) proxies: &'model BTreeMap<Id<{ Kind::Machine }>, Proxy>,
    pub(super) provisional: bool,
}

impl<'model> Model<'model> {
    pub(super) fn disks_pending(&self, machine: &Name, limits: &Limits) -> bool { self.provisional && limits.disk_bytes.is_none() && self.evidence.pending_disk.contains(machine) }

    pub(super) fn reachable(&self, source: &Id<{ Kind::Machine }>, target: &Id<{ Kind::Machine }>, connectivity: Connectivity) -> bool {
        self.paths.reachable(source, target, connectivity == Connectivity::PrivateRoute, self.evidence, self.provisional)
    }

    pub(super) fn admit<'ids, A>(&self, placed: impl Fn(&Workload) -> A) -> Result<(), PlanError>
    where A: Iterator<Item = (&'ids Id<{ Kind::Machine }>, usize)> {
        let hosts = self.requests.values().flat_map(|request| placed(&request.workload).map(move |(machine, copies)| (machine, [(request, copies)])));
        let mut grouped = grouped::<_, _, Vec<_>>(hosts);
        for (&machine, assigned) in &mut grouped {
            if assigned.iter().any(|(request, _)| request.proxy)
                && let Some(proxy) = self.proxies.get(machine)
            {
                assigned.push((&proxy.demand, 1));
            }
        }
        let quotas = self.evidence.quotas.iter().filter_map(|quota| {
            let assigned = grouped.keys().filter(|id| !self.evidence.allocating.contains(id.name())).filter_map(|id| quota.by_machine.get(id.name())).map(|&charge| u128::from(charge));
            quota.conflict(assigned.fold(quota.fixed(self.evidence), u128::saturating_add))
        });
        let faults = grouped.iter().flat_map(|(machine, assigned)| {
            let unsuitable = assigned.iter().filter_map(|(request, _)| request.suitable(machine, self.evidence, self.paths, self.provisional).err());
            let limits = self.evidence.machines.get(machine.name()).into_iter();
            let exceeded = limits.flat_map(|limits| host_conflicts(machine.name(), limits, self.disks_pending(machine.name(), limits), assigned.iter().copied()));
            unsuitable.chain(exceeded)
        });
        let unreachable = self.dependencies.iter().flat_map(|edge| {
            let targets = &placed;
            placed(&edge.workload)
                .filter(move |(source, _)| !targets(&edge.target).any(|(target, _)| self.reachable(source, target, edge.connectivity)))
                .map(|(machine, _)| PlacementConflict::Unreachable { workload: edge.workload.clone(), machine: machine.name().clone(), destination: edge.target.to_string() })
        });
        conflicts(faults.chain(unreachable).chain(quotas))
    }

    fn eligible(&self, request: &Demand, machine: &Id<{ Kind::Machine }>, bounds: &RangeInclusive<usize>) -> Result<(RangeInclusive<usize>, &'model Limits), PlacementConflict> {
        request.suitable(machine, self.evidence, self.paths, self.provisional).and_then(|limits| {
            let pending = self.disks_pending(machine.name(), limits);
            let proxy = self.proxies.get(machine).filter(|_| request.proxy).map(|proxy| &proxy.demand);
            proxy.map(|proxy| proxy.suitable(machine, self.evidence, self.paths, self.provisional)).transpose()?;
            let maximum = Resource::requested(pending)
                .filter_map(|resource| {
                    let reserved = proxy.map_or(0, |proxy| proxy.demand(resource));
                    match limits.capacity(resource).unwrap_or_default().checked_sub(reserved) {
                        Some(available) => available.checked_div(request.demand(resource)),
                        None => Some(0),
                    }
                })
                .min()
                .and_then(|value| usize::try_from(value).ok())
                .map_or(*bounds.end(), |value| value.min(*bounds.end()));
            let minimum = (*bounds.start()).max(1);
            if maximum >= minimum {
                Ok((*bounds.start()..=maximum, limits))
            } else {
                Err(host_conflicts(machine.name(), limits, pending, iter::once((request, minimum)).chain(proxy.map(|proxy| (proxy, 1)))).next().unwrap_or_else(|| PlacementConflict::Count {
                    workload: request.workload.clone(),
                    copies: request.copies,
                    assigned: maximum,
                }))
            }
        })
    }

    pub(super) fn solve(&self, mut options: SolveOptions) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), PlanError> {
        conflicts(self.evidence.quotas.iter().filter_map(|quota| quota.conflict(quota.fixed(self.evidence))))?;
        let indices = self.requests.keys().enumerate().map(|(index, workload)| (workload, index)).collect::<BTreeMap<_, _>>();
        let mut groups = UnionFind::new(indices.len());
        let mut hosts = BTreeMap::new();
        for (index, request) in self.requests.values().enumerate() {
            for machine in request.machines.keys() {
                groups.union(index, *hosts.entry(machine.name()).or_insert(index));
            }
        }
        for edge in self.dependencies {
            indices.get(&edge.workload).zip(indices.get(&edge.target)).into_iter().for_each(|(&left, &right)| {
                groups.union(left, right);
            });
        }
        for quota in &self.evidence.quotas {
            let mut affected = quota.by_machine.keys().filter(|name| !self.evidence.allocating.contains(*name)).filter_map(|name| hosts.get(name).copied());
            if let Some(first) = affected.next() {
                affected.for_each(|other| {
                    groups.union(first, other);
                });
            }
        }
        let components = grouped::<_, _, BTreeSet<_>>(indices.iter().map(|(&workload, &index)| (groups.find_mut(index), [workload])));
        let (placed, refused): (Vec<_>, Vec<_>) = components.into_values().map(|workloads| self.solve_component(&workloads, &mut options)).partition_result();
        let refused = refused.into_iter().map(|error| match error {
            PlanError::Conflicts(found) => Ok(found),
            error => Err(error),
        });
        conflicts(refused.collect::<Result<Vec<_>, _>>()?.into_iter().flatten())?;
        let termination = placed.iter().find_map(|(_, stop)| *stop);
        Ok((placed.into_iter().flat_map(|(assignments, _)| assignments).collect(), termination))
    }

    pub(super) fn eligible_component(&self, component: &BTreeSet<&'model Workload>) -> BTreeMap<&'model Workload, Eligible<'model>> {
        let mut choices = component
            .iter()
            .filter_map(|&workload| Some((workload, self.requests.get(workload)?)))
            .map(|(workload, request)| {
                let (active, omitted) = request.machines.iter().partition_map(|(machine, bounds)| match self.eligible(request, machine, bounds) {
                    Ok(bounds) => Either::Left((machine, bounds)),
                    Err(error) => Either::Right((*bounds.start() > 0, error)),
                });
                (workload, Eligible { active, omitted })
            })
            .collect::<BTreeMap<_, _>>();
        loop {
            let current = &choices;
            let blocked = self.dependencies.iter().flat_map(|edge| {
                let sources = current.get(&edge.workload).into_iter().flat_map(|choice| &choice.active);
                let targets = current.get(&edge.target).into_iter().flat_map(|choice| &choice.active);
                let forward_targets = targets.clone();
                let forwards = sources.clone().filter_map(move |(&source, _)| {
                    (!forward_targets.clone().any(|(&target, _)| self.reachable(source, target, edge.connectivity))).then_some(((&edge.workload, source), [&edge.target]))
                });
                let source_copies = self.requests.get(&edge.workload).map_or(0, |request| request.copies);
                let single_target = self.requests.get(&edge.target).is_some_and(|request| request.copies == 1);
                let source_total = sources.clone().try_fold(0_usize, |sum, (_, (bounds, _))| sum.checked_add(*bounds.end()));
                let backwards = targets.clone().filter_map(move |(&target, _)| {
                    (single_target
                        && sources.clone().any(|(&source, (bounds, _))| {
                            (*bounds.start() > 0 || source_total.is_some_and(|total| total - *bounds.end() < source_copies)) && !self.reachable(source, target, edge.connectivity)
                        }))
                    .then_some(((&edge.target, target), [&edge.workload]))
                });
                forwards.chain(backwards)
            });
            let blocked = grouped::<_, _, BTreeSet<_>>(blocked);
            if blocked.is_empty() {
                break;
            }
            for ((workload, machine), dependencies) in blocked {
                if let Some(eligible) = choices.get_mut(workload)
                    && let Some((bounds, _)) = eligible.active.remove(machine)
                {
                    eligible.omitted.extend(
                        dependencies.into_iter().map(|dependency| {
                            (*bounds.start() > 0, PlacementConflict::Unreachable { workload: workload.clone(), machine: machine.name().clone(), destination: dependency.to_string() })
                        }),
                    );
                }
            }
        }
        choices
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn host_conflicts<'model>(
    machine: &'model Name,
    limits: &'model Limits,
    pending: bool,
    assigned: impl Iterator<Item = (&'model Demand, usize)> + Clone + 'model,
) -> impl Iterator<Item = PlacementConflict> + 'model {
    let ports = grouped::<_, _, Vec<_>>(assigned.clone().filter_map(|(request, copies)| Some((request.port?, [NonZero::new(copies).map(|_| &request.workload)?]))));
    let exceeded = Resource::requested(pending).filter_map(move |resource| {
        let required = assigned.clone().map(|(request, copies)| u128::from(request.demand(resource)) * (copies as u128)).fold(0, u128::saturating_add);
        let observed = limits.capacity(resource);
        (required > u128::from(observed.unwrap_or_default())).then(|| PlacementConflict::Capacity { machine: machine.clone(), resource, required, observed })
    });
    let occupied = ports.into_iter().filter_map(|(port, workloads)| {
        let [first, second, tail @ ..] = workloads.as_slice() else { return None };
        let conflicts = NEVec::from(((**first).clone(), iter::once(*second).chain(tail.iter().copied()).cloned().collect()));
        Some(PlacementConflict::Port { machine: machine.clone(), port, workloads: conflicts })
    });
    exceeded.chain(occupied)
}
