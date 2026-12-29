use core::{iter, num::NonZero, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use zirbana::app::process::Trigger;
use zirbana::container::Run;
use zirbana::errors::grouped;
use zirbana::hosting::{Replicas, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_service_manager::supervision::Logs;

use super::inventory::{Compute, Evidence, Limits, Resource};
use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface, ports, service_memory};
use crate::dependencies::{Effect, Link, Relation};
use crate::errors::{PlacementConflict, require_empty};
use crate::placement::{Candidates, Intent};
use crate::services::{Hosting, Instance, ServicePlacement, Share};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Demand {
    pub workload: Address,
    pub copies: usize = 0,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>> = BTreeMap::new(),
    pub compute: Compute = Compute { .. },
    pub reservations: BTreeMap<Name, Compute> = BTreeMap::new(),
    pub invocations: Option<BTreeMap<Name, usize>> = None,
    pub declared: Compute = Compute { .. },
    pub ports: BTreeSet<NonZero<u16>> = BTreeSet::new(),
    pub requirements: BTreeSet<Address> = BTreeSet::new(),
    pub proxy_bytes: u64 = 0,
    pub elastic: Option<Size> = None,
    pub budgeted: bool = false,
}

impl Demand {
    pub(super) fn pinned(workload: Address, machine: &Id<{ Kind::Machine }>) -> Self { Self { workload, copies: 1, machines: BTreeMap::from([(machine.clone(), 1..=1)]), .. } }

    pub(super) fn server(workload: Address, category: ServiceKind, engine: ServiceEngine, declared: Compute) -> Self {
        let front = service_memory(ServiceKind::ReverseProxy, ServiceEngine::Traefik).filter(|_| interface(category).routing == Routing::Proxied);
        let memory = declared.memory.or_else(|| service_memory(category, engine));
        let compute = Compute { memory, disk_bytes: log_bytes(Logs::default()).saturating_mul(ports(engine).len() as u64), ..declared };
        Self {
            workload,
            compute,
            declared,
            proxy_bytes: front.map_or(0, |Size(bytes)| bytes.get()),
            elastic: memory.filter(|_| declared.memory.is_none() && !matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis)),
            ..
        }
    }

    pub(super) fn assigned(self, hosts: impl IntoIterator<Item = (Id<{ Kind::Machine }>, usize)>) -> Self {
        let machines = hosts.into_iter().map(|(machine, copies)| (machine, copies..=copies)).collect::<BTreeMap<_, _>>();
        Self { copies: machines.values().map(RangeInclusive::end).sum(), machines, ..self }
    }

    pub(super) fn compute_on(&self, machine: &Id<{ Kind::Machine }>) -> Compute { self.reservations.get(machine.name()).copied().unwrap_or(self.compute) }

    fn observed(self, evidence: &Evidence, charge: impl Fn(Compute) -> Compute) -> Self {
        let unobserved = |name: &Name| !evidence.machines.get(name).is_some_and(|limits| limits.available);
        let invocations = self.invocations.map(|active| {
            let earlier = active.into_iter().filter(|(name, _)| unobserved(name));
            let running = evidence.running.get(&self.workload).into_iter().flatten().map(|(name, &copies)| (name.clone(), copies));
            earlier.chain(running).collect()
        });
        let previous = self.reservations.into_iter().filter(|(name, _)| unobserved(name));
        let current = evidence.compute.get(&self.workload).into_iter().flatten().map(|(name, &limits)| (name.clone(), charge(self.compute.reserve(limits))));
        Self { compute: charge(self.compute), reservations: previous.chain(current).collect(), invocations, ..self }
    }

    pub(super) fn requested(self, evidence: &Evidence) -> Self {
        let floor = self.elastic.filter(|_| self.budgeted);
        self.observed(evidence, |compute| Compute { memory: floor.or(compute.memory), ..compute })
    }

    pub(super) fn current(workload: &Address, known: Option<Self>, evidence: &Evidence) -> Self {
        let demand = known.unwrap_or_else(|| Self { workload: workload.clone(), .. });
        let server = evidence.servers.get(workload).filter(|_| demand.compute.memory.is_none() && evidence.runs(workload));
        let demand = match server {
            Some(&(category, engine)) if category != ServiceKind::ReverseProxy => Self::server(demand.workload, category, engine, demand.declared),
            Some(_) | None => demand,
        };
        demand.observed(evidence, |compute| Compute { disk_bytes: 0, ..compute })
    }

    pub(super) fn reviewed(self, evidence: &Evidence) -> Result<Self, PlacementConflict> {
        match evidence.reviewed.get(&self.workload).or_else(|| evidence.released.get(&self.workload)) {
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
                        Err(PlacementConflict::Unsuitable { workload: self.workload, machine: machine.name().clone(), reason: "its recorded copies conflict with its placement rules".to_owned() }),
                    None if assigned != self.copies => Err(PlacementConflict::Count { workload: self.workload, copies: self.copies, assigned }),
                    None => Ok(self.assigned(chosen.map(|(machine, &count)| (machine.clone(), count)))),
                }
            }
        }
    }

    pub(super) fn amount(&self, machine: &Id<{ Kind::Machine }>, limits: &Limits, resource: Resource) -> u64 {
        limits.capacity(resource).map_or(self.declared, |_| self.compute_on(machine)).amount(resource)
    }

    pub(super) fn active(&self, machine: &Id<{ Kind::Machine }>, resource: Resource) -> usize {
        self.invocations.as_ref().filter(|_| resource != Resource::Disk).and_then(|runs| runs.get(machine.name())).copied().unwrap_or_default()
    }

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
    pub current: BTreeMap<Address, Demand>,
    pub inactive: BTreeMap<Address, Demand>,
    pub prerequisites: BTreeSet<Prerequisite>,
}

impl Workloads {
    pub(super) fn get(&self, workload: &Address) -> Option<&Demand> { self.requested.get(workload).or_else(|| self.current.get(workload)) }

    pub(super) fn hosts(&self, workload: &Address) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, usize)> + Clone { self.get(workload).into_iter().flat_map(Demand::hosts) }

    pub(super) fn machine(&self, workload: &Address) -> Option<Id<{ Kind::Machine }>> { self.hosts(workload).next().map(|(machine, _)| machine.clone()) }

    pub(super) fn demands(&self) -> impl Iterator<Item = &Demand> { self.requested.values().chain(self.current.values()).filter(|demand| demand.workload.kind() != Kind::Machine) }

    pub(super) fn locate(&self, required: impl Fn(&Address) -> bool) -> Result<(), PlanError> {
        let ambiguous = self.current.iter().filter(|(workload, demand)| {
            demand.invocations.is_none() && demand.machines.len() > 1 && matches!(workload.kind(), Kind::Instance | Kind::Volume | Kind::Daemon | Kind::Container) && required(workload)
        });
        require_empty(ambiguous.filter_map(|(workload, demand)| {
            Some(PlacementConflict::Unsuitable {
                workload: workload.clone(),
                machine: demand.machines.first_key_value()?.0.name().clone(),
                reason: format!("its location is ambiguous across {}", demand.machines.keys().map(Id::name).format(", ")),
            })
        }))
        .map_err(PlanError::Conflicts)
    }

    pub(super) fn observed(&self, evidence: &Evidence) -> Self {
        let requested = self.requested.iter().map(|(workload, demand)| (workload.clone(), demand.clone().requested(evidence)));
        let running = evidence.hosts();
        let neighbors = self.current.keys().merge(running.keys()).dedup().filter(|workload| !self.requested.contains_key(*workload));
        let current = neighbors.filter_map(|workload| {
            let prior = self.current.get(workload);
            let known = prior.or_else(|| self.inactive.get(workload));
            let retained = evidence.retained.contains_key(workload);
            let refreshed = matches!(workload.kind(), Kind::Process | Kind::Container) || evidence.running.contains_key(workload);
            let elsewhere = prior.into_iter().flat_map(Demand::hosts).filter(|(machine, _)| !(retained || refreshed && evidence.is_available(machine)));
            let here = running.get(workload).into_iter().flatten().map(|(machine, &copies)| (machine, copies));
            let hosts = elsewhere.chain(here).map(|(machine, copies)| (machine.clone(), copies));
            let demand = Demand::current(workload, known.cloned(), evidence).assigned(hosts);
            (demand.copies > 0).then(|| (workload.clone(), demand))
        });
        Self { requested: requested.collect(), current: current.collect(), prerequisites: self.prerequisites.clone(), ..Self::default() }.apportion_memory(evidence, &running)
    }

    pub(crate) fn memory_on(&self, machine: &Id<{ Kind::Machine }>) -> u64 {
        let here = self.requested.values().chain(self.current.values()).filter_map(|demand| {
            let placed = demand.machines.get(machine).map_or(0, |copies| *copies.start());
            let copies = placed.max(demand.active(machine, Resource::Memory));
            Some(demand.elastic.max(demand.compute_on(machine).memory)?.0.get().saturating_mul(copies as u64))
        });
        here.fold(0, u64::saturating_add)
    }

    pub(super) fn apportion_memory(mut self, evidence: &Evidence, running: &BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>) -> Self {
        let staying = self.current.values().flat_map(|demand| demand.hosts().map(move |(machine, copies)| (demand, machine, copies)));
        let changing = self.requested.values().flat_map(|demand| {
            let current = running.get(&demand.workload).into_iter().flatten().filter(move |(machine, _)| demand.invocations.is_some() || demand.machines.contains_key(*machine));
            current.map(move |(machine, &copies)| (demand, machine, copies))
        });
        let here = staying.chain(changing).map(|(demand, machine, copies)| (machine, [(demand, u128::from(demand.compute_on(machine).amount(Resource::Memory)) * copies as u128)]));
        let reduced = grouped::<_, _, Vec<_>>(here).into_iter().filter_map(|(machine, reserved)| {
            let capacity = evidence.machines.get(machine.name()).filter(|limits| limits.available)?.capacity(Resource::Memory)?;
            let capacity = capacity.saturating_sub(reserved.iter().map(|(demand, _)| demand.proxy_bytes).max().unwrap_or_default());
            let (elastic, fixed): (Vec<_>, Vec<_>) =
                reserved.into_iter().partition(|(demand, _)| demand.elastic.is_some() && (demand.machines.len() == 1 || evidence.retained.contains_key(&demand.workload)));
            let left = u128::from(capacity).saturating_sub(fixed.iter().map(|(_, bytes)| bytes).sum());
            let desired = elastic.iter().map(|(_, bytes)| bytes).sum::<u128>();
            let shares = elastic.into_iter().filter(move |_| desired > left);
            Some(shares.map(move |(demand, bytes)| {
                let memory = u64::try_from(bytes * left / desired).ok().and_then(NonZero::new).map(Size);
                (demand.workload.clone(), machine.name().clone(), Compute { memory, ..demand.compute_on(machine) })
            }))
        });
        for (workload, machine, reservation) in reduced.flatten().collect_vec() {
            _ = self.requested.get_mut(&workload).or(self.current.get_mut(&workload)).and_then(|demand| demand.reservations.insert(machine, reservation));
        }
        self
    }

    pub(super) fn with_adjacent_workloads(&self, demand: Demand) -> Self {
        let edges = self.prerequisites.iter().filter(|edge| [&edge.workload, &edge.target].contains(&&demand.workload)).cloned().collect::<BTreeSet<_>>();
        let ends = || edges.iter().flat_map(|edge| [&edge.workload, &edge.target]);
        let linked = |demands: &BTreeMap<Address, Demand>| ends().filter_map(|end| Some((end.clone(), demands.get(end)?.clone()))).collect::<BTreeMap<_, _>>();
        let requested = linked(&self.requested).into_iter().chain([(demand.workload.clone(), demand)]).collect();
        Self { requested, current: linked(&self.current), prerequisites: edges, ..Self::default() }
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
    pub(super) fn demands(&self, stays: impl Fn(&Address) -> bool) -> impl Iterator<Item = Demand> {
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
            let declared = Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus, .. };
            let invocations = run.trigger.is_task().then(BTreeMap::new);
            Demand { invocations, declared, ports, ..spread(workload, &run.on, Compute { disk_bytes: log_bytes(Logs::default()), ..declared }) }
        });
        let containers = self.resources.containers.iter().map(move |container| {
            let declared = Compute { cpus: container.cpus, memory: container.memory, .. };
            let invocations = (container.run == Run::Manual).then(BTreeMap::new);
            Demand { invocations, declared, ..spread((&container.id).into(), &container.on, Compute { disk_bytes: log_bytes(container.logs), ..declared }) }
        });
        let daemons = self.resources.daemons.iter().map(move |daemon| {
            let declared = Compute { cpus: daemon.limits.cpus.map(Cpus::from), memory: daemon.limits.memory, .. };
            Demand { declared, ..spread((&daemon.id).into(), &daemon.on, declared) }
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
                let declared = Compute { cpus: instance.cpus, memory: instance.memory, .. };
                let Demand { workload, compute, elastic, proxy_bytes, .. } = Demand::server(instance.address(), instance.category, *engine, declared);
                let requirements = instance.shares.iter().flat_map(Share::sources).filter(|source| stays(source)).cloned().collect();
                let budgeted = *engine == ServiceEngine::Postgres && declared.memory.is_none();
                Some(Demand { declared, requirements, proxy_bytes, elastic, budgeted, ..spread(workload, on, compute) })
            }
            Hosting::Provider(_) | Hosting::Unserved(_) => None,
        });
        let volumes = self.resources.volumes.iter().map(move |volume| spread((&volume.id).into(), &volume.on, Compute::default()));
        programs.chain(instances).chain(volumes)
    }

    pub(super) fn prerequisites(&self, stays: impl Fn(&Address) -> bool, brings: impl Fn(&Address) -> bool, omitted: &BTreeSet<Link>) -> BTreeSet<Prerequisite> {
        let links = self.dependencies.links().difference(omitted).filter(|link| link.relation.has(Effect::Connects));
        let homes = links
            .clone()
            .filter(|link| link.relation == Relation::Needs && link.from.kind() != Kind::App && link.to.kind() != Kind::Volume)
            .map(|link| (&link.from, &link.to))
            .collect::<BTreeMap<_, _>>();
        let host = |address| iter::successors(Some(address), |address| homes.get(address).copied()).last().unwrap_or(address);
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (Address::from(&run.process.app), [run])));
        let edges = links.filter(|link| stays(&link.from)).flat_map(|link| {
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
