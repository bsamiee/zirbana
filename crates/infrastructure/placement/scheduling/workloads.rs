use core::{iter, num::NonZero, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::app::process::Trigger;
use zirbana::errors::grouped;
use zirbana::hosting::{Replicas, ServiceKind};
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_service_manager::supervision::Logs;

use super::inventory::{Compute, Evidence, Limits, Resource};
use crate::catalog::{Routing, ServiceEngine, interface, ports, service_memory};
use crate::dependencies::{Link, Relation};
use crate::errors::PlacementConflict;
use crate::placement::{Candidates, Intent};
use crate::services::{Hosting, Instance, ServicePlacement, Share};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Demand {
    pub workload: Address,
    pub copies: usize = 0,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>> = BTreeMap::new(),
    pub compute: Compute = Compute { .. },
    pub stated: Compute = Compute { .. },
    pub ports: BTreeSet<NonZero<u16>> = BTreeSet::new(),
    pub requirements: BTreeSet<Address> = BTreeSet::new(),
    pub proxy_bytes: u64 = 0,
    pub elastic: Option<Size> = None,
}

impl Demand {
    pub(super) fn pinned(workload: Address, machine: &Id<{ Kind::Machine }>) -> Self { Self { workload, copies: 1, machines: BTreeMap::from([(machine.clone(), 1..=1)]), .. } }

    pub(super) fn server(workload: Address, category: ServiceKind, engine: ServiceEngine, stated: Compute) -> Self {
        let front = service_memory(ServiceKind::ReverseProxy, ServiceEngine::Traefik).filter(|_| interface(category).routing == Routing::Proxied);
        let memory = stated.memory.or_else(|| service_memory(category, engine));
        let compute = Compute { memory, disk_bytes: log_bytes(Logs::default()).saturating_mul(ports(engine).len() as u64), ..stated };
        Self {
            workload,
            compute,
            stated,
            proxy_bytes: front.map_or(0, |Size(bytes)| bytes.get()),
            elastic: memory.filter(|_| stated.memory.is_none() && !matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis)),
            ..
        }
    }

    pub(super) fn assigned(self, hosts: impl IntoIterator<Item = (Id<{ Kind::Machine }>, usize)>) -> Self {
        let machines = hosts.into_iter().map(|(machine, copies)| (machine, copies..=copies)).collect::<BTreeMap<_, _>>();
        Self { copies: machines.values().map(RangeInclusive::end).sum(), machines, ..self }
    }

    pub(super) fn observed(self, evidence: &Evidence) -> Self { Self { compute: self.compute.reserve(evidence.compute.get(&self.workload).copied().unwrap_or_default()), ..self } }

    pub(super) fn reviewed(self, evidence: &Evidence) -> Result<Self, PlacementConflict> {
        match evidence.reviewed.get(&self.workload) {
            None => Ok(self),
            Some(hosts) => {
                let chosen = hosts.iter().filter(|(_, count)| **count > 0);
                let outside = chosen.clone().map(|(machine, _)| machine).chain(self.machines.keys()).find(|machine| {
                    let copies = hosts.get(*machine).copied().unwrap_or_default();
                    self.machines.get(*machine).is_none_or(|bounds| !bounds.contains(&copies))
                });
                let assigned = hosts.values().copied().fold(0, usize::saturating_add);
                match outside {
                    Some(machine) =>
                        Err(PlacementConflict::Unsuitable { workload: self.workload, machine: machine.name().clone(), reason: "reviewed copies conflict with current placement".to_owned() }),
                    None if assigned != self.copies => Err(PlacementConflict::Count { workload: self.workload, copies: self.copies, assigned }),
                    None => Ok(self.assigned(chosen.map(|(machine, &count)| (machine.clone(), count)))),
                }
            }
        }
    }

    pub(super) fn amount(&self, limits: &Limits, resource: Resource) -> u64 { limits.capacity(resource).map_or(self.stated, |_| self.compute).amount(resource) }

    pub(super) fn hosts(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, usize)> + Clone {
        self.machines.iter().map(|(machine, copies)| (machine, *copies.start())).filter(|(_, copies)| *copies > 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Prerequisite {
    pub workload: Address,
    pub target: Address,
    pub private: bool,
    pub is_new: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Workloads {
    pub requested: BTreeMap<Address, Demand>,
    pub held: BTreeMap<Address, Demand>,
    pub prerequisites: BTreeSet<Prerequisite>,
}

impl Workloads {
    pub(super) fn get(&self, workload: &Address) -> Option<&Demand> { self.requested.get(workload).or_else(|| self.held.get(workload)) }

    pub(super) fn hosts(&self, workload: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, usize)> + Clone { self.get(workload).into_iter().flat_map(Demand::hosts) }

    pub(super) fn machine(&self, workload: &Address) -> Option<Id<{ Kind::Machine }>> { self.hosts(workload).next().map(|(machine, _)| machine.clone()) }

    pub(super) fn demands(&self) -> impl Iterator<Item = &Demand> { self.requested.values().chain(self.held.values()).filter(|demand| demand.workload.kind() != Kind::Machine) }

    pub(crate) fn memory_on(&self, machine: &Id<{ Kind::Machine }>) -> u64 {
        let here = self.requested.values().chain(self.held.values()).filter_map(|demand| Some((demand, *demand.machines.get(machine)?.start())));
        here.filter_map(|(demand, copies)| Some(demand.elastic.or(demand.compute.memory)?.0.get().saturating_mul(copies as u64))).fold(0, u64::saturating_add)
    }

    pub(super) fn apportion_memory(mut self, evidence: &Evidence, running: &BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>) -> Self {
        let staying = self.held.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies)));
        let changing = self.requested.values().flat_map(|demand| {
            let current = running.get(&demand.workload).into_iter().flatten().filter(move |(machine, _)| demand.machines.contains_key(*machine));
            current.map(move |(machine, &copies)| (demand, machine, copies))
        });
        let here = staying.chain(changing).map(|(demand, machine, copies)| (machine, [(demand, u128::from(demand.compute.amount(Resource::Memory)) * copies as u128)]));
        let yielded = grouped::<_, _, Vec<_>>(here).into_iter().filter_map(|(machine, held)| {
            let capacity = evidence.machines.get(machine.name())?.capacity(Resource::Memory)?;
            let capacity = capacity.saturating_sub(held.iter().map(|(demand, _)| demand.proxy_bytes).max().unwrap_or_default());
            let (elastic, fixed): (Vec<_>, Vec<_>) =
                held.into_iter().partition(|(demand, _)| demand.elastic.is_some() && (demand.machines.len() == 1 || evidence.retained.contains_key(&demand.workload)));
            let left = u128::from(capacity).saturating_sub(fixed.iter().map(|(_, bytes)| bytes).sum());
            let wanted = elastic.iter().map(|(_, bytes)| bytes).sum::<u128>();
            let shares = elastic.into_iter().filter(move |_| wanted > left);
            Some(shares.map(move |(demand, bytes)| (demand.workload.clone(), u64::try_from(bytes * left / wanted).ok().and_then(NonZero::new).map(Size))))
        });
        for (workload, memory) in yielded.flatten().collect_vec() {
            self.requested.get_mut(&workload).or(self.held.get_mut(&workload)).into_iter().for_each(|demand| demand.compute.memory = memory);
        }
        self
    }

    pub(super) fn with_adjacent_workloads(&self, demand: Demand) -> Self {
        let edges = self.prerequisites.iter().filter(|edge| [&edge.workload, &edge.target].contains(&&demand.workload)).cloned().collect::<BTreeSet<_>>();
        let ends = || edges.iter().flat_map(|edge| [&edge.workload, &edge.target]);
        let linked = |held: &BTreeMap<Address, Demand>| ends().filter_map(|end| Some((end.clone(), held.get(end)?.clone()))).collect::<BTreeMap<_, _>>();
        let requested = linked(&self.requested).into_iter().chain([(demand.workload.clone(), demand)]).collect();
        Self { requested, held: linked(&self.held), prerequisites: edges }
    }

    pub(super) fn connections(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Id<{ Kind::Machine }>)> {
        let ends = self.prerequisites.iter().filter(|edge| edge.private).map(|edge| match edge.target.kind() {
            Kind::Machine => (&edge.target, &edge.workload),
            _ => (&edge.workload, &edge.target),
        });
        ends.flat_map(|(source, target)| self.hosts(source).cartesian_product(self.hosts(target))).map(|((source, _), (target, _))| (source, target))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    pub(super) fn demands(&self, kept: impl Fn(&Address) -> bool) -> impl Iterator<Item = Demand> {
        let spread = |workload: Address, on: &Candidates, compute: Compute| {
            let bounds = match on.replicas {
                Replicas::Each => 1..=1,
                Replicas::Count(_) => 0..=on.count(),
            };
            Demand { workload, copies: on.count(), machines: on.machines.iter().map(|machine| (machine.clone(), bounds.clone())).collect(), compute, .. }
        };
        let processes = self.processes.iter().map(move |run| {
            let workload = Address::from(&run.process);
            let ports = run.published.into_iter().collect();
            let stated = Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus, .. };
            Demand { stated, ports, ..spread(workload, &run.on, Compute { disk_bytes: log_bytes(Logs::default()), ..stated }) }
        });
        let containers = self.resources.containers.iter().map(move |container| {
            let stated = Compute { cpus: container.cpus, memory: container.memory, .. };
            Demand { stated, ..spread((&container.id).into(), &container.on, Compute { disk_bytes: log_bytes(container.logs), ..stated }) }
        });
        let daemons = self.resources.daemons.iter().map(move |daemon| {
            let stated = Compute { cpus: daemon.limits.cpus.map(Cpus::from), memory: daemon.limits.memory, .. };
            Demand { stated, ..spread((&daemon.id).into(), &daemon.on, stated) }
        });
        let supplied = self
            .resources
            .instances
            .iter()
            .filter(|instance| instance.placed.provider().is_some())
            .flat_map(|instance| instance.shares.iter().flat_map(Share::sources).map(move |source| (source, instance.address())))
            .collect::<BTreeMap<_, _>>();
        let uses = self.dependencies.connections().filter_map(|(program, resource)| Some((program, [resource.clone(), supplied.get(resource)?.clone()])));
        let clients = grouped::<_, _, BTreeSet<_>>(uses);
        let programs = processes.chain(containers).chain(daemons).map(move |demand| {
            let direct = clients.get(&demand.workload);
            let inherited = demand.workload.parent().and_then(|app| clients.get(&app));
            let requirements = iter::chain(direct, inherited).flatten().cloned().collect();
            Demand { requirements, ..demand }
        });
        let instances = self.resources.instances.iter().filter_map(move |instance| match &instance.placed.hosting {
            Hosting::Machine { engine, on } => {
                let stated = Compute { cpus: instance.cpus, memory: instance.memory, .. };
                let Demand { workload, compute, elastic, proxy_bytes, .. } = Demand::server(instance.address(), instance.category, *engine, stated);
                let requirements = instance.shares.iter().flat_map(Share::sources).filter(|source| kept(source)).cloned().collect();
                Some(Demand { stated, requirements, proxy_bytes, elastic, ..spread(workload, on, compute) })
            }
            Hosting::Provider(_) | Hosting::Unserved(_) => None,
        });
        let volumes = self.resources.volumes.iter().map(move |volume| spread((&volume.id).into(), &volume.on, Compute::default()));
        programs.chain(instances).chain(volumes)
    }

    pub(super) fn prerequisites(&self, kept: impl Fn(&Address) -> bool, brings: impl Fn(&Address) -> bool, omitted: &BTreeSet<Link>) -> BTreeSet<Prerequisite> {
        let links = self.dependencies.links().difference(omitted).filter(|link| matches!(link.relation, Relation::Needs | Relation::Uses));
        let homes = links
            .clone()
            .filter(|link| link.relation == Relation::Needs && link.from.kind() != Kind::App && link.to.kind() != Kind::Volume)
            .map(|link| (&link.from, &link.to))
            .collect::<BTreeMap<_, _>>();
        let host = |address| iter::successors(Some(address), |address| homes.get(address).copied()).last().unwrap_or(address);
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (Address::from(&run.process.app), [run])));
        let edges = links.filter(|link| kept(&link.from)).flat_map(|link| {
            let (target, is_new) = (host(&link.to), brings(&link.from));
            match link.from.kind() {
                Kind::App => Either::Left(runs.get(&link.from).into_iter().flatten().map(move |run| {
                    let seeds = matches!(&run.trigger, Trigger::Seed(database) if link.to == link.from.child(Segment::Database(database.clone())));
                    Prerequisite { workload: (&run.process).into(), target: target.clone(), private: target.kind() == Kind::Instance && !seeds, is_new }
                })),
                _ => Either::Right(
                    (target.kind() != Kind::Machine)
                        .then(|| {
                            let workload = host(&link.from);
                            let private = target.kind() == Kind::Instance && matches!(workload.kind(), Kind::Process | Kind::Container | Kind::Daemon);
                            Prerequisite { workload: workload.clone(), target: target.clone(), private, is_new }
                        })
                        .into_iter(),
                ),
            }
        });
        let entries = self.routes.iter().filter_map(|routed| {
            let is_new = brings(&Segment::Route(routed.address.fqdn.clone()).into());
            Some(Prerequisite { workload: routed.route.target.declared()?.clone(), target: self.ingress.as_ref()?.into(), private: true, is_new })
        });
        let provided = self.resources.instances.iter().filter(|instance| instance.placed.machine().is_none()).map(Instance::address).collect::<BTreeSet<_>>();
        edges.chain(entries).filter(|edge| edge.workload != edge.target && !provided.contains(&edge.target)).collect()
    }
}

fn log_bytes(Logs { max_size: Size(size), max_files }: Logs<Size>) -> u64 { size.get().saturating_mul(max_files.get().into()) }
