use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::app::process::Trigger;
use zirbana::errors::grouped;
use zirbana::hosting::Replicas;
use zirbana::reference::{Address, Id, Kind, Segment};

use super::evidence::{Compute, Evidence};
use super::model::total;
use crate::catalog::memory_limit;
use crate::dependencies::Relation;
use crate::placement::{Candidates, Placement, target};
use crate::resources::Run;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Demand {
    pub workload: Address,
    pub copies: usize,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    pub compute: Compute = Compute { .. },
    pub ports: BTreeSet<NonZero<u16>> = BTreeSet::new(),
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

    pub(super) fn demands(&self) -> impl Iterator<Item = &Demand> { self.requested.values().chain(self.held.values()).filter(|demand| demand.workload.kind() != Kind::Machine) }

    pub(super) fn connections(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)> {
        let ends = self.prerequisites.iter().filter(|edge| edge.private).map(|edge| match edge.target.kind() {
            Kind::Machine => (&edge.target, &edge.workload),
            _ => (&edge.workload, &edge.target),
        });
        ends.flat_map(|(source, target)| self.hosts(source).cartesian_product(self.hosts(target).collect_vec())).map(|((source, _), (target, _))| (source, target))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Placement<Candidates, Candidates> {
    pub(super) fn demands(&self) -> impl Iterator<Item = Demand> {
        let spread = |workload: Address, on: &Candidates, compute: Compute| {
            let bounds = match on.replicas {
                Replicas::Each => 1..=1,
                Replicas::Count(_) => 0..=on.count(),
            };
            Demand { workload, copies: on.count(), machines: on.machines.iter().map(|machine| (machine.clone(), bounds.clone())).collect(), compute, .. }
        };
        let entered = self.routes.iter().filter_map(|routed| target(routed).filter(|_| self.ingress.is_some())).collect::<BTreeSet<_>>();
        let processes = self.processes.iter().map(move |run| {
            let demand = spread((&run.process).into(), &run.on, Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus, .. });
            Demand { ports: run.published.filter(|_| !entered.contains(&demand.workload)).into_iter().collect(), ..demand }
        });
        let containers = self.resources.containers.iter().map(move |container| {
            let logs = container.logs.max_size.0.get().saturating_mul(container.logs.max_files.get().into());
            spread((&container.id).into(), &container.on, Compute { disk_bytes: logs, .. })
        });
        let daemons = self.resources.daemons.iter().map(move |daemon| spread((&daemon.id).into(), &daemon.on, Compute { cpus: daemon.limits.cpus, memory: daemon.limits.memory, .. }));
        let instances =
            self.resources.instances.iter().filter_map(move |instance| Some(spread(instance.address(), instance.placed.machine()?, Compute { memory: memory_limit(instance.category), .. })));
        processes.chain(containers).chain(daemons).chain(instances)
    }

    pub(super) fn prerequisites(&self) -> BTreeSet<Prerequisite> {
        let links = self.dependencies.links();
        let served = links.iter().filter(|link| link.relation == Relation::Needs && link.from.kind() != Kind::App).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
        let host = |address| iter::successors(Some(address), |address| served.get(address).copied()).last().unwrap_or(address);
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (Address::from(&run.process.app), [run])));
        let edges = links.iter().filter(|link| matches!(link.relation, Relation::Needs | Relation::Uses)).flat_map(|link| {
            let target = host(&link.to);
            let run = |run: &&Run<Candidates>| {
                let seeds = matches!(&run.trigger, Trigger::Seed(database) if link.to == Address::from(&run.process.app).child(Segment::Database(database.clone())));
                Prerequisite { workload: (&run.process).into(), target: target.clone(), private: target.kind() == Kind::Instance && !seeds }
            };
            match link.from.kind() {
                Kind::App => runs.get(&link.from).into_iter().flatten().map(run).collect_vec(),
                _ => vec![Prerequisite { workload: host(&link.from).clone(), target: target.clone(), private: false }],
            }
        });
        let entries = self.routes.iter().filter_map(|routed| Some(Prerequisite { workload: target(routed)?, target: self.ingress.as_ref()?.into(), private: true }));
        let hosted = self.demands().map(|demand| demand.workload).chain(self.ingress.iter().map(Address::from)).collect::<BTreeSet<_>>();
        edges.chain(entries).filter(|edge| edge.workload != edge.target && hosted.contains(&edge.workload) && hosted.contains(&edge.target)).collect()
    }
}
