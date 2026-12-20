use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOutcome, Variable};
use nonempty_collections::NEBTreeMap;
use num_integer::Integer;
use num_traits::ToPrimitive;
use petgraph::Direction;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use rust_decimal::Decimal;
use zirbana_document::catalog::{Routing, interface};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Target};
use zirbana_document::error::grouped;
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::measure::Size;
use zirbana_document::names::Name;
use zirbana_document::service::Request;

use crate::instances::front;
use crate::network::Routes;
use crate::connection::{Binding, BindingIndex};
use crate::placement::{Candidates, Placement, Replicas};
use crate::shares::Home;
use crate::instances::{Hosting, Instance, InstanceIdentity, Placed};
use crate::error::{PlacementConflict, ScheduleError};
use crate::resources::Resources;
use crate::processes::Run;

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub retained: BTreeMap<Name, Name>,
    pub disk_bytes: BTreeMap<Workload, u64>,
    pub pending_disk: BTreeSet<Name>,
    pub addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub running: BTreeMap<Workload, BTreeMap<Name, usize>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    pub available: bool,
    pub cpus: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub gpus: Option<u32>,
    pub disk_bytes: Option<u64>,
    pub incompatible: BTreeSet<Workload>,
    pub failure_domain: Option<FailureDomain>,
    pub cost: Option<Price>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub currency: String,
    pub per_second: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FailureDomain {
    pub provider: String,
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Workload {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("{_0}")]
    Container(Id<{ Kind::Container }>),
    #[display("{_0}")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("instance:{_0}")]
    Instance(Name),
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Prerequisite {
    pub workload: Workload,
    pub target: Workload,
    pub connectivity: Connectivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Connectivity {
    Colocated,
    PrivateRoute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Resource {
    #[display("CPUs")]
    Cpu,
    #[display("bytes of memory")]
    Memory,
    #[display("GPUs")]
    Gpu,
    #[display("bytes of disk")]
    Disk,
}

// --- [MODEL] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Compute {
    pub cpus: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub gpus: Option<NonZero<u16>>,
}

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: Workload,
    pub copies: usize,
    pub compute: Compute,
}

#[derive(Debug)]
struct Demand {
    workload: Workload,
    copies: usize,
    machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>,
    compute: Compute,
    disk: u64,
    port: Option<NonZero<u16>>,
    ingress: Option<Id<{ Kind::Machine }>>,
}

impl Demand {
    fn new(workload: Workload, copies: usize, machines: BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>, evidence: &Evidence) -> Self {
        let disk = evidence.disk_bytes.get(&workload).copied().unwrap_or_default();
        Self { workload, copies, machines, compute: Compute::default(), disk, port: None, ingress: None }
    }

    fn demand(&self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.compute.cpus.map_or(0, |count| u64::from(count.get())),
            Resource::Memory => self.compute.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.compute.gpus.map_or(0, |count| u64::from(count.get())),
            Resource::Disk => self.disk,
        }
    }

    fn suitable<'evidence>(&self, machine: &Id<{ Kind::Machine }>, evidence: &'evidence Evidence, paths: &Routes) -> Result<&'evidence Limits, PlacementConflict> {
        let workload = &self.workload;
        let name = machine.name();
        let limits = evidence.machines.get(name).ok_or_else(|| PlacementConflict::Unobserved { workload: workload.clone(), machine: name.clone() })?;
        match workload {
            _ if !limits.available => Err(PlacementConflict::Unavailable { workload: workload.clone(), machine: name.clone() }),
            _ if let Some(ingress) = &self.ingress
                && !paths.reachable(ingress, machine, true, &evidence.addresses) =>
                Err(PlacementConflict::Ingress { workload: workload.clone(), machine: name.clone(), ingress: ingress.name().clone() }),
            Workload::Instance(name)
                if let Some(retained) = evidence.retained.get(name)
                    && retained != machine.name() =>
                Err(PlacementConflict::Retained { workload: workload.clone(), machine: machine.name().clone(), retained: retained.clone() }),
            _ if limits.incompatible.contains(workload) => Err(PlacementConflict::Incompatible { workload: workload.clone(), machine: name.clone() }),
            _ => Ok(limits),
        }
    }
}

impl Limits {
    fn capacity(&self, resource: Resource) -> Option<u64> {
        match resource {
            Resource::Cpu => self.cpus.map(u64::from),
            Resource::Memory => self.memory_bytes,
            Resource::Gpu => self.gpus.map(u64::from),
            Resource::Disk => self.disk_bytes,
        }
    }
}

impl Resource {
    fn requested(pending_disk: bool) -> impl Iterator<Item = Self> { [Self::Cpu, Self::Memory, Self::Gpu].into_iter().chain((!pending_disk).then_some(Self::Disk)) }
}

#[derive(Clone, Copy)]
struct VariablePair {
    count: Variable,
    present: Variable,
}

impl<Machines, Processes> Placement<Machines, Processes> {
    pub fn applications(&self, document: &Document) -> Result<Applications, ScheduleError> { Applications::plan(document, self.processes.iter().map(|run| &run.process.app)) }

    fn requests(
        &self,
        evidence: &Evidence,
        machine_choices: impl Fn(&Machines) -> (usize, BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>),
        process_choices: impl Fn(&Processes) -> (usize, BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>),
    ) -> BTreeMap<Workload, Demand> {
        let exposed = self
            .routes
            .iter()
            .filter_map(|routed| match &routed.route.target {
                Target::Process(reference) => Some(Workload::Process(reference.clone())),
                Target::Container(id) => Some(Workload::Container(id.clone())),
                Target::Identity => None,
            })
            .collect::<BTreeSet<_>>();
        let ingress = |workload: &Workload| self.ingress.as_ref().filter(|_| exposed.contains(workload)).cloned();
        let processes = self.processes.iter().map(|run| {
            let (copies, choices) = process_choices(&run.on);
            let workload = Workload::Process(run.process.clone());
            let ingress = ingress(&workload);
            Demand {
                compute: Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus },
                port: run.port.filter(|_| ingress.is_none()),
                ingress,
                ..Demand::new(workload, copies, choices, evidence)
            }
        });
        let containers = self.resources.containers.iter().map(|container| {
            let (copies, choices) = machine_choices(&container.on);
            let workload = Workload::Container(container.id.clone());
            let request = Demand::new(workload.clone(), copies, choices, evidence);
            Demand { ingress: ingress(&workload), disk: request.disk.saturating_add(container.logs.max_size.0.get().saturating_mul(u64::from(container.logs.max_files.get()))), ..request }
        });
        let daemons = self.resources.daemons.iter().map(|daemon| {
            let (copies, choices) = machine_choices(&daemon.on);
            Demand {
                compute: Compute { cpus: daemon.limits.cpus, memory: daemon.limits.memory, gpus: None },
                ..Demand::new(Workload::Daemon(daemon.id.clone()), copies, choices, evidence)
            }
        });
        let instances = self.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { on, .. } = &instance.placed.form else { return None };
            if matches!((instance.category, &instance.identity), (Category::ReverseProxy, InstanceIdentity::Derived(_))) {
                return None;
            }
            let (copies, choices) = machine_choices(on);
            Some(Demand::new(Workload::Instance(instance.name().clone()), copies, choices, evidence))
        });
        processes.chain(containers).chain(daemons).chain(instances).map(|request| (request.workload.clone(), request)).collect()
    }

    fn dependencies(&self, document: &Document) -> Result<BTreeSet<Prerequisite>, ScheduleError> {
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (&run.process.app, [run])));
        let bindings = BindingIndex::new(&self.resources.instances);
        let links = document.apps.iter().filter_map(|app| Some((app, runs.get(&app.id)?))).flat_map(|(app, processes)| {
            bindings.resolve(app)
                .map(|(_, _, binding)| {
                    binding.map(|binding| match binding {
                        Binding::Service(binding) => match &binding.instance.placed.form {
                            Hosting::Machine { .. } => {
                                let private = matches!(
                                    binding.instance.category,
                                    Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::ObjectStorage | Category::Stream | Category::Queue
                                );
                                Some((Workload::Instance(binding.instance.name().clone()), private))
                            }
                            Hosting::Vendor(_) => None,
                        },
                        Binding::Process(reference) => Some((Workload::Process(reference.clone()), false)),
                    })
                })
                .map(move |dependency| {
                    dependency.map(|dependency| {
                        dependency.into_iter().flat_map(|(target, private)| {
                            processes.iter().map(move |run| Prerequisite { workload: Workload::Process(run.process.clone()), target: target.clone(), connectivity: match private && !run.once.is_task() { true => Connectivity::PrivateRoute, false => Connectivity::Colocated } })
                        })
                    })
                })
        });
        let links = links.collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
        let daemons = self
            .resources
            .daemons
            .iter()
            .flat_map(|daemon| daemon.after.iter().map(|prior| Prerequisite { workload: Workload::Daemon(daemon.id.clone()), target: Workload::Daemon(prior.clone()), connectivity: Connectivity::Colocated }));
        let work = || {
            self.resources
                .instances
                .iter()
                .filter(|instance| matches!(instance.placed.form, Hosting::Machine { .. }))
                .flat_map(|instance| instance.shares.iter().flat_map(move |share| share.kind.work().map(move |work| (instance.name(), work))))
        };
        let homes = work().filter(|(_, work)| matches!(work.home, Home::Here { .. })).map(|(instance, work)| (&work.name, instance)).collect::<BTreeMap<_, _>>();
        let transfers = work()
            .filter(|(_, work)| matches!(work.home, Home::There(_)))
            .filter_map(|(from, work)| Some(Prerequisite { workload: Workload::Instance(from.clone()), target: Workload::Instance((*homes.get(&work.name)?).clone()), connectivity: Connectivity::Colocated }));
        Ok(links.chain(daemons).chain(transfers).filter(|edge| edge.workload != edge.target).collect())
    }
}

impl Placement<Candidates, Candidates> {
    pub fn schedule(&self, document: &Document, environment: &Environment, evidence: Evidence) -> Result<Schedule, ScheduleError> {
        self.applications(document)?;
        let paths = Routes::new(environment, &evidence.addresses);
        Ok(Schedule { requests: self.requests(&evidence, choices, choices), dependencies: self.dependencies(document)?, evidence, intent: self.clone(), paths })
    }
}

#[derive(Debug)]
pub struct Applications {
    pub waves: Vec<Vec<Id<{ Kind::App }>>>,
    pub needs: BTreeMap<Id<{ Kind::App }>, BTreeSet<ProcessReference>>,
}

impl Applications {
    pub fn plan<'a>(document: &Document, apps: impl IntoIterator<Item = &'a Id<{ Kind::App }>>) -> Result<Self, ScheduleError> {
        let mut graph = DiGraph::new();
        let nodes = apps.into_iter().collect::<BTreeSet<_>>().into_iter().map(|id| (id, graph.add_node(id))).collect::<BTreeMap<_, _>>();
        let mut needs = BTreeMap::<_, BTreeSet<_>>::new();
        for app in document.apps.iter().filter(|app| nodes.contains_key(&app.id)) {
            let task = app.processes.values().any(|process| process.once.is_task());
            for need in app.needs.values() {
                let Request::Process(target) = need else { continue };
                match (app.id == target.app, task) {
                    (true, true) => return Err(ScheduleError::TaskDependency { app: app.id.clone(), target: target.clone() }),
                    (true, false) => {}
                    (false, _) => {
                        let source = nodes.get(&target.app).ok_or_else(|| ScheduleError::AppDependency { app: app.id.clone(), target: target.clone() })?;
                        graph.update_edge(*source, nodes[&app.id], ());
                        needs.entry(app.id.clone()).or_default().insert(target.clone());
                    }
                }
            }
        }
        let ordered = toposort(&graph, None).map_err(|cycle| ScheduleError::Cycle(graph[cycle.node_id()].clone()))?;
        let mut depth = BTreeMap::<_, usize>::new();
        let layers = ordered.into_iter().map(|node| {
            let distance = graph.neighbors_directed(node, Direction::Incoming).map(|parent| depth[&parent] + 1).max().unwrap_or_default();
            depth.insert(node, distance);
            (distance, [graph[node].clone()])
        });
        let waves = grouped::<_, _, Vec<_>>(layers).into_values().collect();
        Ok(Self { waves, needs })
    }
}

#[derive(Debug)]
pub struct Schedule {
    requests: BTreeMap<Workload, Demand>,
    dependencies: BTreeSet<Prerequisite>,
    evidence: Evidence,
    intent: Placement<Candidates, Candidates>,
    paths: Routes,
}

impl Schedule {
    pub fn prerequisites(&self) -> impl Iterator<Item = &Prerequisite> { self.dependencies.iter() }

    pub fn eligibility(&self, workload: &Workload) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>)> {
        let model = Model { requests: &self.requests, dependencies: &self.dependencies, evidence: &self.evidence, paths: &self.paths, disk: DiskAdmission::Deferred(&self.evidence.pending_disk) };
        self.requests.get(workload).into_iter().flat_map(|request| {
            request.machines.iter().map(move |(machine, bounds)| (request, machine, bounds))
        }).map(move |(request, machine, bounds)| (machine, model.eligible(request, machine, bounds)))
    }

    pub fn solve(self, budget: Option<Duration>) -> Result<Placement, ScheduleError> {
        let Self { requests, dependencies, evidence, paths, intent: Placement { resources, processes, routes, ingress, .. } } = self;
        let take = |workload: Workload| ScheduleError::Infeasible(vec![workload]);
        let model = Model { requests: &requests, dependencies: &dependencies, evidence: &evidence, paths: &paths, disk: DiskAdmission::Deferred(&evidence.pending_disk) };
        let mut assigned = model.solve(budget)?;
        let pending_disk = assigned.values().flat_map(BTreeMap::keys).filter(|id| model.disks_pending(id.name(), &evidence.machines[id.name()])).map(|id| id.name().clone()).collect();
        let gateway = requests
            .values()
            .filter_map(|request| Some((request.ingress.as_ref()?, assigned.get(&request.workload)?)))
            .flat_map(|(source, assignments)| assignments.keys().map(move |destination| (source, destination)));
        let services = dependencies
            .iter()
            .filter(|edge| edge.connectivity == Connectivity::PrivateRoute)
            .filter_map(|edge| Some((assigned.get(&edge.workload)?, assigned.get(&edge.target)?)))
            .flat_map(|(sources, destinations)| sources.keys().cartesian_product(destinations.keys()));
        let private_paths = paths.selected(&gateway.chain(services).collect());
        let mut machine = |workload: Workload| assigned.remove(&workload).and_then(|assignments| assignments.into_keys().next()).ok_or_else(|| take(workload));
        let containers = resources.containers.into_iter().map(|container| machine(Workload::Container(container.id.clone())).map(|on| zirbana_document::local::Container { on, ..container }));
        let containers = containers.collect::<Result<Vec<_>, _>>()?;
        let daemons = resources.daemons.into_iter().map(|daemon| machine(Workload::Daemon(daemon.id.clone())).map(|on| zirbana_document::local::Daemon { on, ..daemon }));
        let daemons = daemons.collect::<Result<Vec<_>, _>>()?;
        let mut instances = resources
            .instances
            .into_iter()
            .map(|instance| {
                let name = instance.name().clone();
                let form = match instance.placed.form {
                    Hosting::Vendor(form) => Hosting::Vendor(form),
                    Hosting::Machine { member, .. } => Hosting::Machine { member, on: machine(Workload::Instance(name))? },
                };
                Ok(Instance { placed: Placed { form, ..instance.placed }, ..instance })
            })
            .collect::<Result<Vec<_>, ScheduleError>>()?;
        let storage_hosts = instances
            .iter()
            .filter_map(|instance| match (&instance.placed.form, interface(instance.category).routing) {
                (Hosting::Machine { on, .. }, Routing::Proxied) => Some(on.clone()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        instances.extend(storage_hosts.into_iter().filter_map(|on| front(|member| Placed { form: Hosting::Machine { member, on }, major: None, r#move: None })));
        let processes = processes
            .into_iter()
            .map(|run| {
                let workload = Workload::Process(run.process.clone());
                let on = assigned.remove(&workload).and_then(NEBTreeMap::try_from_map).ok_or_else(|| take(workload))?;
                Ok(Run { on, ..run })
            })
            .collect::<Result<Vec<_>, ScheduleError>>()?;
        Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes, ingress, private_paths, pending_disk })
    }
}

impl Placement {
    fn assigned_requests(&self, evidence: &Evidence) -> BTreeMap<Workload, Demand> {
        self.requests(
            evidence,
            |machine| (1, BTreeMap::from([(machine.clone(), 1..=1)])),
            |assignments| {
                let machines = assignments.iter().map(|(id, count)| (id.clone(), count.get()..=count.get())).collect();
                (assignments.values().into_iter().map(|count| count.get()).sum(), machines)
            },
        )
    }

    pub fn allocations(&self) -> impl Iterator<Item = Allocation<'_>> {
        let processes = self.processes.iter().flat_map(|run| run.on.iter().map(move |(machine, copies)| Allocation {
            machine, workload: Workload::Process(run.process.clone()), copies: copies.get(),
            compute: Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus },
        }));
        let daemons = self.resources.daemons.iter().map(|daemon| Allocation {
            machine: &daemon.on, workload: Workload::Daemon(daemon.id.clone()), copies: 1,
            compute: Compute { cpus: daemon.limits.cpus, memory: daemon.limits.memory, gpus: None },
        });
        let containers = self.resources.containers.iter().map(|unit| Allocation {
            machine: &unit.on, workload: Workload::Container(unit.id.clone()), copies: 1, compute: Compute::default(),
        });
        let instances = self.resources.instances.iter().filter_map(|instance| match &instance.placed.form {
            Hosting::Vendor(_) => None,
            Hosting::Machine { on, .. } => Some(Allocation {
                machine: on, workload: Workload::Instance(instance.name().clone()), copies: 1, compute: Compute::default(),
            }),
        });
        processes.chain(daemons).chain(containers).chain(instances)
    }

    pub fn admit(&self, document: &Document, evidence: &Evidence) -> Result<(), ScheduleError> {
        let requests = self.assigned_requests(evidence);
        (Model { requests: &requests, dependencies: &self.dependencies(document)?, evidence, paths: &self.private_paths, disk: DiskAdmission::Required(&self.pending_disk) })
            .admit(|workload| requests.get(workload).into_iter().flat_map(|request| &request.machines).map(|(id, copies)| (id, *copies.start())))
    }
}

// --- [ASSIGNMENT] ----------------------------------------------------------------------

fn choices(candidates: &Candidates) -> (usize, BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>) {
    let bounds = match candidates.replicas {
        Replicas::Every => 1..=1,
        Replicas::Count(count) => 0..=usize::from(count.get()),
    };
    (candidates.count(), candidates.machines.iter().map(|id| (id.clone(), bounds.clone())).collect())
}

fn conflicts(faults: impl Iterator<Item = PlacementConflict>) -> Result<(), ScheduleError> {
    let faults = faults.collect::<Vec<_>>();
    match faults.is_empty() {
        true => Ok(()),
        false => Err(ScheduleError::Conflicts(faults)),
    }
}

fn host_conflicts<'a>(machine: &'a Name, limits: &'a Limits, pending: bool, assigned: impl Iterator<Item = (&'a Demand, usize)> + Clone + 'a) -> impl Iterator<Item = PlacementConflict> + 'a {
    let ports = grouped::<_, _, Vec<_>>(assigned.clone().filter_map(|(request, copies)| Some((request.port?, [NonZero::new(copies).map(|_| &request.workload)?]))));
    let exceeded = Resource::requested(pending).filter_map(move |resource| {
        let required = assigned.clone().map(|(request, copies)| u128::from(request.demand(resource)) * (copies as u128)).sum();
        let observed = limits.capacity(resource);
        (required > u128::from(observed.unwrap_or_default())).then(|| PlacementConflict::Capacity { machine: machine.clone(), resource, required, observed })
    });
    let occupied = ports.into_iter().filter(|(_, workloads)| workloads.len() > 1).map(|(port, workloads)| PlacementConflict::Port {
        machine: machine.clone(),
        port,
        workloads: workloads.into_iter().cloned().collect(),
    });
    exceeded.chain(occupied)
}

struct Model<'a> {
    requests: &'a BTreeMap<Workload, Demand>,
    dependencies: &'a BTreeSet<Prerequisite>,
    evidence: &'a Evidence,
    paths: &'a Routes,
    disk: DiskAdmission<'a>,
}

enum DiskAdmission<'a> {
    Deferred(&'a BTreeSet<Name>),
    Required(&'a BTreeSet<Name>),
}

impl Model<'_> {
    fn disks_pending(&self, machine: &Name, limits: &Limits) -> bool { limits.disk_bytes.is_none() && matches!(self.disk, DiskAdmission::Deferred(pending) if pending.contains(machine)) }

    fn admit<'ids, A>(&self, placed: impl Fn(&Workload) -> A) -> Result<(), ScheduleError>
    where A: Iterator<Item = (&'ids Id<{ Kind::Machine }>, usize)> {
        let hosts = self.requests.values().flat_map(|request| placed(&request.workload).map(move |(machine, copies)| (machine, [(request, copies)])));
        let grouped = grouped::<_, _, Vec<_>>(hosts);
        let faults = grouped.iter().flat_map(|(machine, assigned)| {
            let unsuitable = assigned.iter().filter_map(|(request, _)| request.suitable(machine, self.evidence, self.paths).err());
            let exceeded = self.evidence.machines.get(machine.name()).into_iter().flat_map(|limits| {
                let missing = limits.disk_bytes.is_none() && matches!(self.disk, DiskAdmission::Required(pending) if pending.contains(machine.name()));
                let unavailable = missing.then(|| PlacementConflict::PendingDisk { machine: machine.name().clone() });
                let exceeded = host_conflicts(machine.name(), limits, missing || self.disks_pending(machine.name(), limits), assigned.iter().copied());
                iter::chain(unavailable, exceeded)
            });
            unsuitable.chain(exceeded)
        });
        let unreachable = self.dependencies.iter().flat_map(|edge| {
            let targets = &placed;
            placed(&edge.workload)
                .filter(move |(source, _)| !targets(&edge.target).any(|(target, _)| self.paths.reachable(source, target, edge.connectivity == Connectivity::PrivateRoute, &self.evidence.addresses)))
                .map(|(machine, _)| PlacementConflict::Unreachable { workload: edge.workload.clone(), machine: machine.name().clone(), dependency: edge.target.clone() })
        });
        conflicts(faults.chain(unreachable))
    }

    fn eligible(&self, request: &Demand, machine: &Id<{ Kind::Machine }>, bounds: &RangeInclusive<usize>) -> Result<RangeInclusive<usize>, PlacementConflict> {
        request.suitable(machine, self.evidence, self.paths).and_then(|limits| {
            let pending = self.disks_pending(machine.name(), limits);
            let maximum = Resource::requested(pending)
                .filter_map(|resource| {
                    let demand = NonZero::new(request.demand(resource))?;
                    Some(limits.capacity(resource).unwrap_or_default() / demand)
                })
                .min()
                .and_then(|value| usize::try_from(value).ok())
                .map_or(*bounds.end(), |value| value.min(*bounds.end()));
            let minimum = (*bounds.start()).max(1);
            match maximum >= minimum {
                true => Ok(*bounds.start()..=maximum),
                false => Err(host_conflicts(machine.name(), limits, pending, iter::once((request, minimum))).next().unwrap_or_else(|| PlacementConflict::Count {
                    workload: request.workload.clone(),
                    copies: request.copies,
                    assigned: maximum,
                })),
            }
        })
    }

    fn solve(&self, budget: Option<Duration>) -> Result<BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, ScheduleError> {
        let Self { requests, dependencies, evidence, paths, .. } = *self;
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        match budget {
            Some(remaining) if remaining.is_zero() => return Err(ScheduleError::Interrupted),
            Some(remaining) => problem.set_time_limit(remaining),
            None => {}
        }
        let copies = requests.values().map(|request| request.copies).sum::<usize>();
        let domains = 1.0 + (copies as f64);
        let retention = domains * (domains + 1.0);
        let mut refused = Vec::new();
        let mut hosts = BTreeMap::<_, Vec<_>>::new();
        let mut workloads = BTreeMap::new();

        for request in requests.values() {
            let (choices, omitted): (Vec<_>, Vec<_>) = request.machines.iter().partition_map(|(machine, bounds)| {
                let availability = self.eligible(request, machine, bounds).map(|bounds| (machine, *bounds.start(), *bounds.end(), &evidence.machines[machine.name()]));
                match availability {
                    Ok(choice) => Either::Left(choice),
                    Err(reason) => Either::Right((*bounds.start() > 0, reason)),
                }
            });

            let available = choices.iter().map(|(_, _, maximum, _)| maximum).sum::<usize>();
            let short = available < request.copies;
            refused.extend(omitted.into_iter().filter_map(|(required, reason)| (short || required).then_some(reason)));
            if short {
                refused.push(PlacementConflict::Count { workload: request.workload.clone(), copies: request.copies, assigned: available });
                continue;
            }

            let mut failure_domains = BTreeMap::<_, Vec<_>>::new();
            let assigned = choices
                .into_iter()
                .map(|(machine, lower, upper, limits)| {
                    let lower = lower.max(request.copies.saturating_sub(available - upper));
                    let bounds = (lower as f64, upper as f64);
                    let count = problem.add_integer_var(if upper == 1 { -1.0 } else { 0.0 }, bounds);
                    let present = match upper {
                        1 => count,
                        _ => {
                            let present = problem.add_binary_var(-1.0);
                            problem.add_constraint([(count, 1.0), (present, -bounds.1)], ComparisonOp::Le, 0.0);
                            problem.add_constraint([(present, 1.0), (count, -1.0)], ComparisonOp::Le, 0.0);
                            present
                        }
                    };
                    let running = evidence.running.get(&request.workload).and_then(|running| running.get(machine.name())).copied().unwrap_or_default().min(upper);
                    if running > 0 {
                        let kept = problem.add_var(-retention, (0.0, running as f64));
                        problem.add_constraint([(kept, 1.0), (count, -1.0)], ComparisonOp::Le, 0.0);
                    }
                    if let Some(domain) = &limits.failure_domain {
                        failure_domains.entry(domain).or_default().push((present, -1.0));
                    }
                    let variables = VariablePair { count, present };
                    hosts.entry(machine).or_default().push((request, variables, lower));
                    (machine, variables)
                })
                .collect::<BTreeMap<_, _>>();
            problem.add_constraint(assigned.values().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, request.copies as f64);
            for slots in failure_domains.into_values() {
                let used = problem.add_var(-domains, (0.0, 1.0));
                problem.add_constraint(iter::once((used, 1.0)).chain(slots), ComparisonOp::Le, 0.0);
            }
            workloads.insert(&request.workload, assigned);
        }
        conflicts(refused.into_iter())?;

        let prices = hosts.keys().map(|id| evidence.machines[id.name()].cost.as_ref()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let maximum = prices.first().and_then(|first| {
            prices
                .iter()
                .all(|rate| rate.currency == first.currency && rate.per_second >= Decimal::ZERO)
                .then(|| prices.iter().map(|price| price.per_second).max())
                .flatten()
                .filter(|rate| !rate.is_zero())
        });
        let mut refused = Vec::new();
        for (id, assigned) in hosts {
            let limits = &evidence.machines[id.name()];
            let pending = self.disks_pending(id.name(), limits);
            refused.extend(host_conflicts(id.name(), limits, pending, assigned.iter().map(|&(request, _, lower)| (request, lower))));
            let cost = maximum.and_then(|maximum| limits.cost.as_ref()?.per_second.checked_div(maximum)?.to_f64());
            if let Some(cost) = cost.filter(|&cost| cost > 0.0) {
                let used = problem.add_var(cost / domains, (0.0, 1.0));
                for (_, slot, _) in &assigned {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                }
            }
            for resource in Resource::requested(pending) {
                let terms = assigned.iter().filter_map(|(request, slot, _)| Some((slot.count, NonZero::new(request.demand(resource))?.get())));
                if let Some(unit) = terms.clone().map(|(_, demand)| demand).reduce(|a, b| a.gcd(&b)) {
                    let available = limits.capacity(resource).unwrap_or_default() / unit;
                    problem.add_constraint(terms.into_iter().map(|(count, demand)| (count, (demand / unit) as f64)), ComparisonOp::Le, available as f64);
                }
            }
            let ports = grouped::<_, _, Vec<_>>(assigned.iter().filter_map(|(request, slot, _)| Some((request.port?, [(slot.present, 1.0)]))));
            for terms in ports.into_values().filter(|terms| terms.len() > 1) {
                problem.add_constraint(terms, ComparisonOp::Le, 1.0);
            }
        }
        conflicts(refused.into_iter())?;

        for edge in dependencies {
            let sources = workloads.get(&edge.workload).into_iter().flatten();
            for (source, slot) in sources {
                let targets = workloads.get(&edge.target).into_iter().flatten().filter(|(target, _)| paths.reachable(source, target, edge.connectivity == Connectivity::PrivateRoute, &evidence.addresses));
                problem.add_constraint(iter::once((slot.present, 1.0)).chain(targets.map(|(_, target)| (target.present, -1.0))), ComparisonOp::Le, 0.0);
            }
        }
        let solution = match problem.solve() {
            Ok(SolveOutcome::Solution(solution)) => solution,
            Ok(_) => return Err(ScheduleError::Interrupted),
            Err(microlp::Error::Infeasible) => return Err(ScheduleError::Infeasible(workloads.into_keys().cloned().collect())),
            Err(error) => return Err(error.into()),
        };
        let assigned: BTreeMap<_, BTreeMap<_, _>> = workloads
            .into_iter()
            .map(|(workload, slots)| {
                let placements = slots
                    .into_iter()
                    .filter_map(|(id, slot)| {
                        let count = NonZero::new(solution.var_value(slot.count).round().to_usize()?)?;
                        Some((id.clone(), count))
                    })
                    .collect();
                (workload.clone(), placements)
            })
            .collect();
        self.admit(|workload| assigned.get(workload).into_iter().flatten().map(|(id, count)| (id, count.get())))?;
        Ok(assigned)
    }
}
