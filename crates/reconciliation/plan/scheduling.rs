use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::{ComparisonOp, OptimizationDirection, Problem, SolutionStatus, SolveOptions, SolveOutcome, TerminationReason, Variable};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use petgraph::Direction;
use petgraph::algo::tarjan_scc;
use petgraph::graph::DiGraph;
use petgraph::unionfind::UnionFind;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use zirbana_document::application::Once;
use zirbana_document::catalog::{Member, Routing, interface};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Move, Target};
use zirbana_document::error::{Refusal, Subject, grouped};
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::measure::Size;
use zirbana_document::names::Name;
use zirbana_document::service::Request;

use crate::PlanError;
use crate::connection::{Binding, Bindings};
use crate::error::PlacementConflict;
use crate::network::Routes;
use crate::placement::{Candidates, Placement, Replicas};
use crate::resources::{Resources, Run};
use crate::services::{Hosting, Instance, Placed, PostgresInstallationError, collisions, front};

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub machines: BTreeMap<Name, Limits>,
    pub retained: BTreeMap<Name, Name>,
    pub disk_bytes: BTreeMap<Workload, u64>,
    pub compute: BTreeMap<Workload, Compute>,
    pub pending_disk: BTreeSet<Name>,
    pub addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub pending_network: BTreeSet<Name>,
    pub overlay_addresses: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub running: BTreeMap<Workload, BTreeMap<Name, usize>>,
    pub allocating: BTreeSet<Name>,
    pub quotas: Vec<Quota>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub scope: String,
    pub name: String,
    pub remaining: u64,
    pub by_machine: BTreeMap<Name, u64>,
}

impl Quota {
    fn fixed(&self, evidence: &Evidence) -> u128 { evidence.allocating.iter().filter_map(|machine| self.by_machine.get(machine)).map(|&charge| u128::from(charge)).sum() }

    fn conflict(&self, required: u128) -> Option<PlacementConflict> {
        (required > u128::from(self.remaining)).then(|| PlacementConflict::Quota { scope: self.scope.clone(), name: self.name.clone(), required, remaining: self.remaining })
    }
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
    #[display("memory")]
    Memory,
    #[display("GPUs")]
    Gpu,
    #[display("disk")]
    Disk,
}

// --- [MODEL] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compute {
    pub cpus: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub gpus: Option<NonZero<u16>>,
}

impl Compute {
    fn reserve(self, other: Self) -> Self {
        Self { cpus: self.cpus.max(other.cpus), memory: core::cmp::max_by_key(self.memory, other.memory, |size| size.map(|size| size.0)), gpus: self.gpus.max(other.gpus) }
    }
}

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: Workload,
    pub copies: usize,
    pub compute: Compute,
    pub disk_bytes: u64,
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
    transfer: Option<Move>,
    proxy: bool,
}

impl Demand {
    fn demand(&self, resource: Resource) -> u64 {
        match resource {
            Resource::Cpu => self.compute.cpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Memory => self.compute.memory.map_or(0, |Size(bytes)| bytes.get()),
            Resource::Gpu => self.compute.gpus.map_or(0, |count| NonZero::<u64>::from(count).get()),
            Resource::Disk => self.disk,
        }
    }

    fn suitable<'evidence>(&self, machine: &Id<{ Kind::Machine }>, evidence: &'evidence Evidence, paths: &Routes, deferred: bool) -> Result<&'evidence Limits, PlacementConflict> {
        let workload = &self.workload;
        let name = machine.name();
        let limits = evidence.machines.get(name).ok_or_else(|| PlacementConflict::Unobserved { workload: workload.clone(), machine: name.clone() })?;
        match workload {
            _ if !limits.available => Err(PlacementConflict::Unavailable { workload: workload.clone(), machine: name.clone() }),
            _ if let Some(ingress) = &self.ingress
                && (!evidence.machines.get(ingress.name()).is_some_and(|observed| observed.available) || !paths.reachable(ingress, machine, true, evidence, deferred)) =>
                Err(PlacementConflict::Ingress { workload: workload.clone(), machine: name.clone(), ingress: ingress.name().clone() }),
            Workload::Instance(instance)
                if let Some(retained) = evidence.retained.get(instance)
                    && retained != machine.name() =>
                Err(self.transfer.map_or_else(
                    || PlacementConflict::Retained { workload: workload.clone(), machine: machine.name().clone(), retained: retained.clone() },
                    |method| PlacementConflict::Transfer { workload: workload.clone(), machine: machine.name().clone(), retained: retained.clone(), method },
                )),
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
    upper: u32,
}

struct Assignment<'placement, Machines, Processes> {
    workload: Workload,
    on: Either<&'placement Machines, &'placement Processes>,
    compute: Compute,
    extra_disk: u64,
    port: Option<NonZero<u16>>,
    transfer: Option<Move>,
    proxy: bool,
}

impl<Machines, Processes> Placement<Machines, Processes> {
    pub fn applications(&self, document: &Document) -> Result<Applications, PlanError> { Applications::plan(document, self.processes.iter().map(|run| &run.process.app)) }

    fn workloads(&self) -> impl Iterator<Item = Assignment<'_, Machines, Processes>> {
        let processes = self.processes.iter().map(|run| Assignment {
            workload: Workload::Process(run.process.clone()),
            on: Either::Right(&run.on),
            compute: Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus },
            extra_disk: 0,
            port: run.published,
            transfer: None,
            proxy: false,
        });
        let containers = self.resources.containers.iter().map(|container| Assignment {
            workload: Workload::Container(container.id.clone()),
            on: Either::Left(&container.on),
            compute: Compute::default(),
            extra_disk: container.logs.max_size.0.get().saturating_mul(NonZero::<u64>::from(container.logs.max_files).get()),
            port: None,
            transfer: None,
            proxy: false,
        });
        let daemons = self.resources.daemons.iter().map(|daemon| Assignment {
            workload: Workload::Daemon(daemon.id.clone()),
            on: Either::Left(&daemon.on),
            compute: Compute { cpus: daemon.limits.cpus, memory: daemon.limits.memory, gpus: None },
            extra_disk: 0,
            port: None,
            transfer: None,
            proxy: false,
        });
        let instances = self.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machine { member, on } = &instance.placed.form else { return None };
            let memory = match member {
                Member::Redis | Member::Valkey => zirbana_document::catalog::redis::memory_limit(instance.category),
                _ => None,
            };
            Some(Assignment {
                workload: Workload::Instance(instance.name().clone()),
                on: Either::Left(on),
                compute: Compute { memory, ..Compute::default() },
                extra_disk: 0,
                port: None,
                transfer: instance.placed.r#move,
                proxy: matches!(interface(instance.category).routing, Routing::Proxied),
            })
        });
        processes.chain(containers).chain(daemons).chain(instances)
    }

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
        self.workloads()
            .map(|Assignment { workload, on, compute, extra_disk, port, transfer, proxy }| {
                let (copies, machines) = on.either(&machine_choices, &process_choices);
                let ingress = self.ingress.as_ref().filter(|_| exposed.contains(&workload)).cloned();
                let (prior, disk) = self.demands.get(&workload).copied().unwrap_or_default();
                let observed = evidence.compute.get(&workload).copied().unwrap_or_default();
                let fresh_disk = evidence.disk_bytes.get(&workload).copied().unwrap_or_default().saturating_add(extra_disk);
                let port = port.filter(|_| ingress.is_none());
                let request = Demand { workload: workload.clone(), copies, machines, compute: compute.reserve(prior).reserve(observed), disk: fresh_disk.max(disk), port, ingress, transfer, proxy };
                (workload, request)
            })
            .collect()
    }

    fn dependencies(&self, document: &Document) -> Result<BTreeSet<Prerequisite>, PlanError> {
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (&run.process.app, [run])));
        let bindings = Bindings::new(&self.resources.instances);
        let links = document.apps.iter().filter_map(|app| Some((app, runs.get(&app.id)?))).flat_map(|(app, processes)| {
            app.needs
                .iter()
                .map(|(key, request)| {
                    bindings.bind(app, key, request).map(|binding| {
                        (
                            key,
                            match binding {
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
                            },
                        )
                    })
                })
                .map(move |dependency| {
                    dependency.map(|(key, dependency)| {
                        dependency.into_iter().flat_map(move |(target, private)| {
                            processes.iter().map(move |run| {
                                let seed = matches!(&run.once, Once::Seed { database } if database == key);
                                let connectivity = if private && !seed { Connectivity::PrivateRoute } else { Connectivity::Colocated };
                                Prerequisite { workload: Workload::Process(run.process.clone()), target: target.clone(), connectivity }
                            })
                        })
                    })
                })
        });
        let links = links.collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
        let daemons = self.resources.daemons.iter().flat_map(|daemon| {
            daemon.after.iter().map(|prior| Prerequisite { workload: Workload::Daemon(daemon.id.clone()), target: Workload::Daemon(prior.clone()), connectivity: Connectivity::Colocated })
        });
        let transfers = bindings.transfers().filter_map(|(from, _, _, target, _)| match (&from.placed.form, &target.placed.form) {
            (Hosting::Machine { .. }, Hosting::Machine { .. }) =>
                Some(Prerequisite { workload: Workload::Instance(from.name().clone()), target: Workload::Instance(target.name().clone()), connectivity: Connectivity::Colocated }),
            _ => None,
        });
        Ok(links.chain(daemons).chain(transfers).filter(|edge| edge.workload != edge.target).collect())
    }
}

impl Placement<Candidates, Candidates> {
    pub fn schedule(&self, document: &Document, environment: &Environment, evidence: Evidence) -> Result<Schedule, PlanError> {
        self.applications(document)?;
        let installations = self.resources.instances.iter().filter_map(|instance| {
            instance
                .postgres_installation()
                .and_then(|installation| installation.map(|installation| installation.parameters(&environment.postgres)).transpose())
                .err()
                .map(|source| PostgresInstallationError { instance: instance.name().clone(), source })
        });
        NEVec::try_from_vec(installations.collect()).map_or(Ok(()), |faults| Err(PlanError::Installations(faults)))?;
        let paths = Routes::new(document, environment, &evidence);
        let retained = self.resources.instances.iter().filter_map(|instance| {
            let Hosting::Vendor(vendor) = &instance.placed.form else { return None };
            let machine = evidence.retained.get(instance.name())?;
            Some(PlacementConflict::HostedTransfer { instance: instance.name().clone(), machine: machine.clone(), vendor: Box::new(vendor.clone()) })
        });
        conflicts(retained)?;
        let requests = self.requests(&evidence, choices, choices);
        let candidates = requests.values().filter(|request| request.proxy).flat_map(|request| request.machines.keys()).collect::<BTreeSet<_>>();
        let scheduled =
            candidates.into_iter().map(|id| front(Some(id.name()), |member| Placed { form: Hosting::Machine { member, on: id.clone() }, major: None, r#move: None }).map(|instance| (id, instance)));
        let (templates, refused): (Vec<_>, Vec<_>) = scheduled.partition_result();
        let names = self.resources.instances.iter().map(Instance::name).collect::<BTreeSet<_>>();
        let within = Subject::from(&environment.id);
        let reserved = templates.iter().filter_map(|(id, instance)| {
            let name = instance.as_ref()?.name();
            names.contains(name).then(|| Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Instance, name: name.clone() }, by: NEBTreeSet::new(Subject::from(*id)) })
        });
        NEVec::try_from_vec(refused.into_iter().chain(reserved).collect()).map_or(Ok(()), |faults| Err(PlanError::Refused(faults)))?;
        let proxies = templates
            .into_iter()
            .filter_map(|(id, instance)| {
                let instance = instance?;
                let workload = Workload::Instance(instance.name().clone());
                let compute = evidence.compute.get(&workload).copied().unwrap_or_default();
                let disk = evidence.disk_bytes.get(&workload).copied().unwrap_or_default();
                let demand = Demand { workload, copies: 1, machines: BTreeMap::new(), compute, disk, port: None, ingress: None, transfer: None, proxy: false };
                Some((id.clone(), Proxy { instance, demand }))
            })
            .collect();
        Ok(Schedule { requests, dependencies: self.dependencies(document)?, evidence, intent: self.clone(), paths, within, proxies })
    }
}

#[derive(Debug)]
pub struct Applications {
    pub waves: Vec<Vec<Id<{ Kind::App }>>>,
    pub needs: BTreeMap<Id<{ Kind::App }>, BTreeSet<ProcessReference>>,
}

impl Applications {
    pub fn plan<'document>(document: &Document, apps: impl IntoIterator<Item = &'document Id<{ Kind::App }>>) -> Result<Self, PlanError> {
        let mut graph = DiGraph::new();
        let nodes = apps.into_iter().collect::<BTreeSet<_>>().into_iter().map(|id| (id, graph.add_node(id))).collect::<BTreeMap<_, _>>();
        let mut needs = BTreeMap::<_, BTreeSet<_>>::new();
        let mut faults = Vec::new();
        for (app, &node) in document.apps.iter().filter_map(|app| Some((app, nodes.get(&app.id)?))) {
            let task = app.processes().any(|(_, process)| matches!(process.once, Once::Release));
            for need in app.needs.values() {
                let Request::Process(target) = need else { continue };
                match (app.id == target.app, task) {
                    (true, true) => faults.push(DependencyError::Task { app: app.id.clone(), target: target.clone() }),
                    (true, false) if app.processes().count() == 1 => faults.push(DependencyError::SelfReference(target.clone())),
                    (true, false) => {}
                    (false, _) if let Some(&source) = nodes.get(&target.app) => {
                        graph.update_edge(source, node, ());
                        needs.entry(app.id.clone()).or_default().insert(target.clone());
                    }
                    (false, _) => faults.push(DependencyError::Missing { app: app.id.clone(), target: target.clone() }),
                }
            }
        }
        let components = tarjan_scc(&graph);
        let cycles = components.iter().filter(|ring| ring.len() > 1).flatten().filter_map(|&node| graph.node_weight(node).map(|&app| app.clone())).sorted_unstable().collect();
        faults.extend(NEVec::try_from_vec(cycles).map(DependencyError::Cycle));
        NEVec::try_from_vec(faults).map_or(Ok(()), |faults| Err(PlanError::Dependencies(faults)))?;
        let mut depth = BTreeMap::<_, usize>::new();
        let layers = components.into_iter().rev().flatten().filter_map(|node| {
            let distance = graph.neighbors_directed(node, Direction::Incoming).filter_map(|parent| depth.get(&parent).map(|depth| depth + 1)).max().unwrap_or_default();
            depth.insert(node, distance);
            graph.node_weight(node).map(|&app| (distance, [app.clone()]))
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
    within: Subject,
    proxies: BTreeMap<Id<{ Kind::Machine }>, Proxy>,
}

#[derive(Debug)]
struct Proxy {
    instance: Instance<Placed>,
    demand: Demand,
}

impl Schedule {
    pub fn prerequisites(&self) -> impl Iterator<Item = &Prerequisite> { self.dependencies.iter() }

    pub fn eligibility(&self, workload: &Workload) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>)> {
        let model = Model {
            requests: &self.requests,
            dependencies: &self.dependencies,
            evidence: &self.evidence,
            paths: &self.paths,
            proxies: &self.proxies,
            provisional_routes: true,
            disk: DiskAdmission::Deferred(&self.evidence.pending_disk),
        };
        let component = self.requests.keys().collect();
        let reachable = model.eligible_component(&component).remove(workload);
        self.requests.get(workload).into_iter().flat_map(|request| request.machines.keys()).filter_map(move |machine| {
            let eligible = reachable.as_ref()?;
            let result = match eligible.active.get(machine) {
                Some((bounds, _)) => Ok(bounds.clone()),
                None => Err(eligible.omitted.iter().find_map(|(_, error)| (error.machine() == Some(machine.name())).then(|| error.clone()))?),
            };
            Some((machine, result))
        })
    }

    pub fn solve(&self, options: SolveOptions) -> Result<Placement, PlanError> {
        let Self { requests, dependencies, evidence, paths, within, intent, proxies } = self;
        let Placement { resources, processes, routes, ingress, .. } = intent.clone();
        let take = |workload: Workload| PlanError::Solve(SolveError::Infeasible(NEVec::new(workload)));
        let model = Model { requests, dependencies, evidence, paths, proxies, provisional_routes: true, disk: DiskAdmission::Deferred(&evidence.pending_disk) };
        let (mut assigned, termination) = model.solve(options)?;
        let pending_disk =
            assigned.values().flat_map(BTreeMap::keys).filter(|id| evidence.machines.get(id.name()).is_some_and(|limits| model.disks_pending(id.name(), limits))).map(|id| id.name().clone()).collect();
        let gateway = requests
            .values()
            .filter_map(|request| Some((request.ingress.as_ref()?, assigned.get(&request.workload)?)))
            .flat_map(|(source, assignments)| assignments.keys().map(move |destination| (source, destination)));
        let services = dependencies
            .iter()
            .filter(|edge| edge.connectivity == Connectivity::PrivateRoute)
            .filter_map(|edge| Some((assigned.get(&edge.workload)?, assigned.get(&edge.target)?)))
            .flat_map(|(sources, destinations)| sources.keys().cartesian_product(destinations.keys()));
        let private_paths = paths.clone().selected(&gateway.chain(services).collect());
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
            .collect::<Result<Vec<_>, PlanError>>()?;
        let storage_hosts = instances
            .iter()
            .filter_map(|instance| match (&instance.placed.form, interface(instance.category).routing) {
                (Hosting::Machine { on, .. }, Routing::Proxied) => Some(on.clone()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let proxies = storage_hosts.iter().filter_map(|id| proxies.get(id));
        instances.extend(proxies.clone().map(|proxy| proxy.instance.clone()));
        NEVec::try_from_vec(collisions(&instances, within).collect()).map_or(Ok(()), |faults| Err(PlanError::Refused(faults)))?;
        let processes = processes
            .into_iter()
            .map(|run| {
                let workload = Workload::Process(run.process.clone());
                let on = assigned.remove(&workload).and_then(NEBTreeMap::try_from_map).ok_or_else(|| take(workload))?;
                Ok(Run { on, ..run })
            })
            .collect::<Result<Vec<_>, PlanError>>()?;
        let demands = requests.values().chain(proxies.map(|proxy| &proxy.demand)).map(|request| (request.workload.clone(), (request.compute, request.disk))).collect();
        Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes, ingress, private_paths, pending_disk, demands, termination })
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
        self.workloads().flat_map(move |assignment| {
            let workload = assignment.workload;
            let (compute, disk_bytes) = self.demands.get(&workload).copied().unwrap_or((assignment.compute, assignment.extra_disk));
            let hosts = match assignment.on {
                Either::Left(machine) => Either::Left(iter::once((machine, NonZero::<usize>::MIN))),
                Either::Right(hosts) => Either::Right(hosts.iter().map(|(machine, &copies)| (machine, copies))),
            };
            hosts.map(move |(machine, copies)| Allocation { machine, workload: workload.clone(), copies: copies.get(), compute, disk_bytes })
        })
    }

    pub fn admit(&self, document: &Document, environment: &Environment, evidence: &Evidence) -> (Routes, Result<(), PlanError>) {
        let requests = self.assigned_requests(evidence);
        let paths = Routes::new(document, environment, evidence);
        let admission = self.dependencies(document).and_then(|dependencies| {
            (Model {
                requests: &requests,
                dependencies: &dependencies,
                evidence,
                paths: &paths,
                proxies: &BTreeMap::new(),
                provisional_routes: false,
                disk: DiskAdmission::Required(&self.pending_disk),
            })
            .admit(|workload| requests.get(workload).into_iter().flat_map(|request| &request.machines).map(|(id, copies)| (id, *copies.start())))
            .map_err(PlanError::Conflicts)
        });
        (paths, admission)
    }
}

// --- [ASSIGNMENT] ----------------------------------------------------------------------

fn choices(candidates: &Candidates) -> (usize, BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>) {
    let bounds = match candidates.replicas {
        Replicas::Every => 1..=1,
        Replicas::Count(count) => 0..=NonZero::<usize>::from(count).get(),
    };
    (candidates.count(), candidates.machines.iter().map(|id| (id.clone(), bounds.clone())).collect())
}

fn conflicts(faults: impl Iterator<Item = PlacementConflict>) -> Result<(), PlanError> { NEVec::try_from_vec(faults.collect()).map_or(Ok(()), |faults| Err(PlanError::Conflicts(faults))) }

fn host_conflicts<'model>(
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

#[derive(Clone, Copy)]
struct Model<'model> {
    requests: &'model BTreeMap<Workload, Demand>,
    dependencies: &'model BTreeSet<Prerequisite>,
    evidence: &'model Evidence,
    paths: &'model Routes,
    proxies: &'model BTreeMap<Id<{ Kind::Machine }>, Proxy>,
    provisional_routes: bool,
    disk: DiskAdmission<'model>,
}

#[derive(Clone, Copy)]
enum DiskAdmission<'model> {
    Deferred(&'model BTreeSet<Name>),
    Required(&'model BTreeSet<Name>),
}

struct Eligible<'model> {
    active: BTreeMap<&'model Id<{ Kind::Machine }>, (RangeInclusive<usize>, &'model Limits)>,
    omitted: Vec<(bool, PlacementConflict)>,
}

impl Eligible<'_> {
    fn total(&self) -> usize { self.active.values().map(|(bounds, _)| *bounds.end()).fold(0, usize::saturating_add) }

    fn refusals(&self, needed: usize, workload: &Workload) -> impl Iterator<Item = PlacementConflict> {
        let available = self.total();
        let short = available < needed;
        self.omitted.iter().filter(move |(required, _)| short || *required).map(|(_, reason)| reason.clone()).chain(short.then(|| PlacementConflict::Count {
            workload: workload.clone(),
            copies: needed,
            assigned: available,
        }))
    }
}

impl<'model> Model<'model> {
    fn disks_pending(&self, machine: &Name, limits: &Limits) -> bool { limits.disk_bytes.is_none() && matches!(self.disk, DiskAdmission::Deferred(pending) if pending.contains(machine)) }

    fn reachable(&self, source: &Id<{ Kind::Machine }>, target: &Id<{ Kind::Machine }>, connectivity: Connectivity) -> bool {
        self.paths.reachable(source, target, connectivity == Connectivity::PrivateRoute, self.evidence, self.provisional_routes)
    }

    fn admit<'ids, A>(&self, placed: impl Fn(&Workload) -> A) -> Result<(), NEVec<PlacementConflict>>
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
            let unsuitable = assigned.iter().filter_map(|(request, _)| request.suitable(machine, self.evidence, self.paths, self.provisional_routes).err());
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
                .filter(move |(source, _)| !targets(&edge.target).any(|(target, _)| self.reachable(source, target, edge.connectivity)))
                .map(|(machine, _)| PlacementConflict::Unreachable { workload: edge.workload.clone(), machine: machine.name().clone(), dependency: edge.target.clone() })
        });
        NEVec::try_from_vec(faults.chain(unreachable).chain(quotas).collect()).map_or(Ok(()), Err)
    }

    fn eligible(&self, request: &Demand, machine: &Id<{ Kind::Machine }>, bounds: &RangeInclusive<usize>) -> Result<(RangeInclusive<usize>, &'model Limits), PlacementConflict> {
        request.suitable(machine, self.evidence, self.paths, self.provisional_routes).and_then(|limits| {
            let pending = self.disks_pending(machine.name(), limits);
            let proxy = self.proxies.get(machine).filter(|_| request.proxy).map(|proxy| &proxy.demand);
            proxy.map(|proxy| proxy.suitable(machine, self.evidence, self.paths, self.provisional_routes)).transpose()?;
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

    fn solve(&self, mut options: SolveOptions) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), PlanError> {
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
        match NEVec::try_from_vec(refused) {
            None => {
                let termination = placed.iter().find_map(|(_, stop)| *stop);
                Ok((placed.into_iter().flat_map(|(assignments, _)| assignments).collect(), termination))
            }
            Some(refused) if refused.iter().all(|error| matches!(error, SolveError::Conflicts(_))) => {
                let (head, tail) = refused.into_nonempty_iter().next();
                let SolveError::Conflicts(mut combined) = head else { return Err(PlanError::Solve(head)) };
                combined.extend(
                    tail.filter_map(|failure| match failure {
                        SolveError::Conflicts(conflicts) => Some(conflicts),
                        _ => None,
                    })
                    .flatten(),
                );
                Err(PlanError::Conflicts(combined))
            }
            Some(refused) if refused.len() == NonZero::<usize>::MIN => Err(PlanError::Solve(refused.into_nonempty_iter().next().0)),
            Some(refused) => Err(PlanError::Components(refused)),
        }
    }

    fn eligible_component(&self, component: &BTreeSet<&'model Workload>) -> BTreeMap<&'model Workload, Eligible<'model>> {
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
                            (*bounds.start() > 0 || source_total.is_some_and(|total| total - *bounds.end() < source_copies))
                                && !self.reachable(source, target, edge.connectivity)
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
                        dependencies
                            .into_iter()
                            .map(|dependency| (*bounds.start() > 0, PlacementConflict::Unreachable { workload: workload.clone(), machine: machine.name().clone(), dependency: dependency.clone() })),
                    );
                }
            }
        }
        choices
    }

    fn solve_component(
        &self,
        component: &BTreeSet<&Workload>,
        options: &mut SolveOptions,
    ) -> Result<(BTreeMap<Workload, BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, Option<TerminationReason>), SolveError> {
        let Self { requests, dependencies, evidence, .. } = *self;
        let choices = self.eligible_component(component);
        let faults = choices.iter().filter_map(|(&workload, eligible)| Some(eligible.refusals(requests.get(workload)?.copies, workload))).flatten().collect();
        NEVec::try_from_vec(faults).map_or(Ok(()), |faults| Err(SolveError::Conflicts(faults)))?;
        let assigned = choices
            .iter()
            .map(|(&workload, eligible)| {
                let required = requests.get(workload)?.copies;
                let forced = eligible.active.values().map(|(bounds, _)| *bounds.start()).fold(0, usize::saturating_add);
                let use_upper = match (eligible.total() == required, forced == required) {
                    (true, _) => Some(true),
                    (false, true) => Some(false),
                    _ => None,
                }?;
                let hosts = eligible
                    .active
                    .iter()
                    .filter_map(|(&machine, (bounds, _))| {
                        let copies = if use_upper { *bounds.end() } else { *bounds.start() };
                        Some((machine.clone(), NonZero::new(copies)?))
                    })
                    .collect();
                Some((workload.clone(), hosts))
            })
            .collect::<Option<BTreeMap<_, BTreeMap<_, _>>>>();
        if let Some(assigned) = assigned {
            self.admit(|workload| assigned.get(workload).into_iter().flatten().map(|(id, count)| (id, count.get()))).map_err(SolveError::Conflicts)?;
            return Ok((assigned, None));
        }
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let (mut retained, mut zones, mut spread, mut expense) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut hosts = BTreeMap::new();
        let mut workloads = BTreeMap::new();

        for (workload, eligible) in choices {
            let infeasible = || SolveError::Infeasible(NEVec::new(workload.clone()));
            let request = requests.get(workload).ok_or_else(infeasible)?;
            let value = |copies| u32::try_from(copies).map_err(|_| SolveError::Count { workload: workload.clone(), copies });
            let available = eligible.total();
            let mut failure_domains = BTreeMap::<_, Vec<_>>::new();
            let assignments = eligible
                .active
                .into_iter()
                .map(|(machine, (range, limits))| {
                    let upper = *range.end();
                    let lower = (*range.start()).max(request.copies.saturating_sub(available - upper));
                    let cap = value(upper)?;
                    let count = match (lower, upper) {
                        (0, 1) => problem.add_binary_var(0.0),
                        _ => problem.add_integer_var(0.0, (f64::from(value(lower)?), f64::from(cap))),
                    };
                    let present = match upper {
                        1 => count,
                        _ => {
                            let present = problem.add_binary_var(0.0);
                            problem.add_constraint([(count, 1.0), (present, -f64::from(cap))], ComparisonOp::Le, 0.0);
                            problem.add_constraint([(present, 1.0), (count, -1.0)], ComparisonOp::Le, 0.0);
                            present
                        }
                    };
                    spread.push((present, -1.0));
                    if let Some(&copies) = evidence.running.get(workload).and_then(|running| running.get(machine.name())) {
                        let kept = problem.add_integer_var(0.0, (0.0, f64::from(value(copies.min(upper))?)));
                        problem.add_constraint([(kept, 1.0), (count, -1.0)], ComparisonOp::Le, 0.0);
                        retained.push((kept, -1.0));
                    }
                    if let Some(domain) = &limits.failure_domain {
                        failure_domains.entry(domain).or_default().push((present, -1.0));
                    }
                    let variables = VariablePair { count, present, upper: cap };
                    hosts.entry(machine).or_insert_with(|| (limits, Vec::new())).1.push((request, variables, lower, cap));
                    Ok((machine, variables))
                })
                .collect::<Result<BTreeMap<_, _>, SolveError>>()?;
            problem.add_constraint(assignments.values().map(|slot| (slot.count, 1.0)), ComparisonOp::Eq, f64::from(value(request.copies)?));
            for slots in failure_domains.into_values() {
                let used = problem.add_binary_var(0.0);
                zones.push((used, -1.0));
                problem.add_constraint(iter::once((used, 1.0)).chain(slots), ComparisonOp::Le, 0.0);
            }
            workloads.insert(workload, assignments);
        }
        let prices = hosts.values().map(|(limits, _)| limits.cost.as_ref()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let maximum = prices.first().and_then(|first| {
            prices
                .iter()
                .all(|rate| rate.currency.eq_ignore_ascii_case(&first.currency) && rate.per_second >= Decimal::ZERO)
                .then(|| prices.iter().map(|price| price.per_second).max())
                .flatten()
                .filter(|rate| !rate.is_zero())
        });
        let mut refused = Vec::new();
        let mut activation = BTreeMap::new();
        let mut forced_hosts = BTreeSet::new();
        for (id, (limits, slots)) in hosts {
            let pending = self.disks_pending(id.name(), limits);
            let proxied = slots.iter().filter(|(request, _, _, _)| request.proxy);
            let proxy = self.proxies.get(id).filter(|_| proxied.clone().next().is_some());
            let fixed_proxy = proxy.filter(|_| proxied.clone().any(|(_, _, lower, _)| *lower > 0)).map(|proxy| (&proxy.demand, 1));
            refused.extend(host_conflicts(id.name(), limits, pending, slots.iter().map(|&(request, _, lower, _)| (request, lower)).chain(fixed_proxy)));
            if !evidence.allocating.contains(id.name()) && slots.iter().any(|(_, _, lower, _)| *lower > 0) {
                forced_hosts.insert(id.name());
            }
            let proxy_count = proxy.map(|proxy| {
                let used = problem.add_binary_var(0.0);
                for (_, slot, _, _) in proxied.clone() {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                }
                problem.add_constraint(iter::once((used, 1.0)).chain(proxied.map(|(_, slot, _, _)| (slot.present, -1.0))), ComparisonOp::Le, 0.0);
                (&proxy.demand, used, 1)
            });
            let cost = maximum.and_then(|maximum| Some(limits.cost.as_ref()?.per_second.checked_div(maximum)?.as_f64()));
            let optional_quota = !evidence.allocating.contains(id.name()) && evidence.quotas.iter().any(|quota| quota.by_machine.contains_key(id.name()));
            if optional_quota || cost.is_some_and(|cost| cost > 0.0) {
                let used = problem.add_binary_var(0.0);
                activation.insert(id.name(), used);
                expense.extend(cost.filter(|&cost| cost > 0.0).map(|cost| (used, cost)));
                for (_, slot, _, _) in &slots {
                    problem.add_constraint([(slot.present, 1.0), (used, -1.0)], ComparisonOp::Le, 0.0);
                }
            }
            for resource in Resource::requested(pending) {
                let counts = slots.iter().map(|&(request, slot, _, upper)| (request, slot.count, upper));
                let terms = counts.chain(proxy_count).filter_map(|(request, variable, upper)| Some((variable, NonZero::new(request.demand(resource))?.get(), upper)));
                capacity(&mut problem, terms, limits.capacity(resource).unwrap_or_default());
            }
            let ports = grouped::<_, _, Vec<_>>(slots.iter().filter_map(|(request, slot, _, _)| Some((request.port?, [(slot.present, 1.0)]))));
            for terms in ports.into_values().filter(|terms| terms.len() > 1) {
                problem.add_constraint(terms, ComparisonOp::Le, 1.0);
            }
        }
        refused.extend(evidence.quotas.iter().filter_map(|quota| {
            let forced = forced_hosts.iter().filter_map(|machine| quota.by_machine.get(*machine)).map(|&charge| u128::from(charge));
            quota.conflict(forced.fold(quota.fixed(evidence), u128::saturating_add))
        }));
        NEVec::try_from_vec(refused).map_or(Ok(()), |conflicts| Err(SolveError::Conflicts(conflicts)))?;
        for quota in &evidence.quotas {
            let remaining = quota.remaining.saturating_sub(u64::try_from(quota.fixed(evidence)).unwrap_or(u64::MAX));
            let terms = quota
                .by_machine
                .iter()
                .filter(|(machine, _)| !evidence.allocating.contains(*machine))
                .filter_map(|(machine, &charge)| Some((*activation.get(machine)?, NonZero::new(charge)?.get(), 1)));
            capacity(&mut problem, terms, remaining);
        }

        for edge in dependencies.iter().filter(|edge| component.contains(&edge.workload)) {
            let sources = workloads.get(&edge.workload).into_iter().flatten();
            for (source, slot) in sources {
                let targets = workloads.get(&edge.target).into_iter().flatten().filter(|(target, _)| self.reachable(source, target, edge.connectivity));
                problem.add_constraint(iter::once((slot.present, 1.0)).chain(targets.map(|(_, target)| (target.present, -1.0))), ComparisonOp::Le, 0.0);
            }
        }
        let (solution, termination) = optimize(problem, [retained, zones, spread], expense, options).map_err(|error| match error {
            SolveError::Solver(microlp::Error::Infeasible) => NEVec::try_from_vec(workloads.keys().map(|key| (*key).clone()).collect()).map_or(error, SolveError::Infeasible),
            other => other,
        })?;
        let allocations: BTreeMap<_, BTreeMap<_, _>> = workloads
            .into_iter()
            .map(|(workload, slots)| {
                let placements = slots
                    .into_iter()
                    .filter_map(|(id, slot)| {
                        let value = solution.var_value(slot.count).round();
                        let count = NonZero::new(value.to_u32()?).filter(|count| count.get() <= slot.upper)?;
                        let count = NonZero::<usize>::try_from(count).ok()?;
                        Some((id.clone(), count))
                    })
                    .collect();
                (workload.clone(), placements)
            })
            .collect();
        self.admit(|workload| allocations.get(workload).into_iter().flatten().map(|(id, count)| (id, count.get()))).map_err(SolveError::Conflicts)?;
        Ok((allocations, termination))
    }
}

// --- [SOLVER] --------------------------------------------------------------------------

fn capacity(problem: &mut Problem, terms: impl Iterator<Item = (Variable, u64, u32)> + Clone, limit: u64) {
    const RADIX: u32 = 1 << 18;
    let radix = u64::from(RADIX);
    for (variable, _, _) in terms.clone().filter(|(_, weight, _)| *weight > limit) {
        problem.add_constraint([(variable, 1.0)], ComparisonOp::Eq, 0.0);
    }
    let terms = terms.filter(|(_, weight, _)| *weight <= limit);
    let maximum = terms.clone().map(|(_, weight, copies)| u128::from(weight) * u128::from(copies)).fold(0, u128::saturating_add);
    let unit = terms.clone().map(|(_, weight, _)| weight).reduce(gcd).unwrap_or(1);
    let limit = limit / unit;
    let terms = terms.map(|(count, weight, upper)| (count, weight / unit, upper));
    if maximum / u128::from(unit) <= u128::from(limit) {
        return;
    }
    if let Ok(bound) = u32::try_from(limit)
        && bound <= 1_000_000
    {
        let coefficient = |weight| f64::from(u32::try_from(weight).unwrap_or(u32::MAX).min(bound + 1));
        problem.add_constraint(terms.map(|(count, weight, _)| (count, coefficient(weight))), ComparisonOp::Le, f64::from(bound));
        return;
    }
    let carry_limit = terms.clone().map(|(_, _, upper)| f64::from(upper)).sum::<f64>() + 1.0;
    let mut place = 1_u64;
    let mut carry = None;
    loop {
        let next = place.checked_mul(radix).filter(|&next| next <= limit);
        let higher = next.map(|_| problem.add_integer_var(0.0, (0.0, carry_limit)));
        let slack = problem.add_integer_var(0.0, (0.0, f64::from(RADIX - 1)));
        let digit = |value| u32::try_from(value / place % radix).unwrap_or_default();
        let digits = terms.clone().filter_map(|(count, weight, _)| Some((count, f64::from(NonZero::new(digit(weight))?.get()))));
        problem.add_constraint(digits.chain([(slack, 1.0)]).chain(carry.map(|lower| (lower, 1.0))).chain(higher.map(|upper| (upper, -f64::from(RADIX)))), ComparisonOp::Eq, f64::from(digit(limit)));
        let Some(next) = next else { break };
        carry = higher;
        place = next;
    }
}

fn gcd(left: u64, right: u64) -> u64 {
    match right {
        0 => left,
        _ => gcd(right, left % right),
    }
}

fn optimize(mut problem: Problem, integral: [Vec<(Variable, f64)>; 3], expense: Vec<(Variable, f64)>, budget: &mut SolveOptions) -> Result<(microlp::Solution, Option<TerminationReason>), SolveError> {
    let mut options = budget.clone();
    let mut objectives = integral.into_iter().map(|terms| (terms, true)).chain([(expense, false)]).filter(|(terms, _)| !terms.is_empty()).peekable();
    let mut best = None;
    loop {
        let tier_objective = objectives.next();
        options.time_limit = budget.time_limit;
        options.node_limit = budget.node_limit;
        let mut tier = problem.clone();
        let goal = tier_objective.as_ref().map(|(terms, integer)| {
            let goal = if *integer { tier.add_integer_var(1.0, (f64::NEG_INFINITY, 0.0)) } else { tier.add_var(1.0, (0.0, f64::INFINITY)) };
            tier.add_constraint(terms.iter().copied().chain([(goal, -1.0)]), ComparisonOp::Eq, 0.0);
            goal
        });
        let outcome = tier.solve_with(options.clone())?;
        let stats = outcome.stats();
        budget.time_limit = budget.time_limit.map(|remaining| remaining.saturating_sub(stats.elapsed));
        budget.node_limit = budget.node_limit.map(|remaining| remaining.saturating_sub(stats.nodes_solved));
        match outcome {
            SolveOutcome::Interrupted(search) =>
                break best.map(|solution| (solution, Some(search.termination_reason()))).ok_or_else(|| SolveError::Interrupted { reason: search.termination_reason(), stats }),
            SolveOutcome::Solution(solution) if solution.status() != SolutionStatus::Optimal || objectives.peek().is_none() => {
                let stop = (solution.status() != SolutionStatus::Optimal).then(|| solution.termination_reason());
                break Ok((solution, stop));
            }
            SolveOutcome::Solution(solution) => {
                tier_objective.into_iter().for_each(|(terms, integer)| {
                    let bound = if integer { solution.objective().round() } else { solution.objective() + options.tolerances.feasibility };
                    problem.add_constraint(terms, ComparisonOp::Le, bound);
                });
                options.warm_start = Some(solution.iter().filter(|(variable, _)| Some(*variable) != goal).collect());
                best = Some(solution);
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DependencyError {
    #[error("application readiness cycles involve {}", _0.iter().format(", "))]
    Cycle(NEVec<Id<{ Kind::App }>>),
    #[error("{app} requires {target} in this placement")]
    Missing { app: Id<{ Kind::App }>, target: ProcessReference },
    #[error("a release task of {app} requires {target} before its own app starts")]
    Task { app: Id<{ Kind::App }>, target: ProcessReference },
    #[error("{0} cannot depend on itself")]
    SelfReference(ProcessReference),
}

#[derive(Debug, thiserror::Error)]
pub enum SolveError {
    #[error("{workload} requests {copies} copies, above the supported solver range")]
    Count { workload: Workload, copies: usize },
    #[error("{}", _0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("placement solver: {0}")]
    Solver(#[from] microlp::Error),
    #[error("placement ended before a feasible assignment was found ({}, {} nodes)", termination(*reason), stats.nodes_solved)]
    Interrupted { reason: TerminationReason, stats: microlp::Stats },
    #[error("no joint assignment for {}", _0.iter().format(", "))]
    Infeasible(NEVec<Workload>),
}

const fn termination(reason: TerminationReason) -> &'static str {
    match reason {
        TerminationReason::TimeLimit => "time limit reached",
        TerminationReason::NodeLimit => "node limit reached",
        TerminationReason::MipGap => "relative gap reached",
        TerminationReason::ProvenOptimal => "optimal",
        _ => "solver stopped",
    }
}
