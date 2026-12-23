use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::SolveOptions;
use nonempty_collections::{NEBTreeMap, NEVec};
use zirbana::app::process::Once;
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::route::Target;
use zirbana::service::{Move, ServiceKind};

use self::model::{Demand, Model, Proxy};
use crate::PlanError;
use crate::catalog::{Member, Routing, interface};
use crate::connection::{Binding, Bindings};
use crate::errors::{PlacementConflict, conflicts, refused, service};
use crate::network::Routes;
use crate::placement::{Candidates, Placement, Replicas};
use crate::resources::{Resources, Run};
use crate::services::{Hosting, Instance, Placed, collisions, front};

// --- [MODULES] -------------------------------------------------------------------------

mod applications;
mod evidence;
mod model;
mod solver;

pub use applications::Applications;
pub use evidence::{Compute, Evidence, FailureDomain, Limits, Price, Quota, Resource, Workload};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: Workload,
    pub copies: usize,
    pub compute: Compute,
    pub disk_bytes: u64,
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

impl Schedule {
    pub fn prerequisites(&self) -> impl Iterator<Item = &Prerequisite> { self.dependencies.iter() }

    pub fn eligibility(&self, workload: &Workload) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>)> {
        let model = self.model();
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

    const fn model(&self) -> Model<'_> { Model { requests: &self.requests, dependencies: &self.dependencies, evidence: &self.evidence, paths: &self.paths, proxies: &self.proxies, provisional: true } }

    pub fn solve(&self, options: SolveOptions) -> Result<Placement, PlanError> {
        let Self { requests, dependencies, evidence: _, paths, within, intent, proxies } = self;
        let Placement { resources, processes, routes, ingress, .. } = intent.clone();
        let unassigned = |workload: Workload| PlanError::Conflicts(NEVec::new(PlacementConflict::Joint(NEVec::new(workload))));
        let (mut assigned, termination) = self.model().solve(options)?;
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
        let mut machine = |workload: Workload| assigned.remove(&workload).and_then(|assignments| assignments.into_keys().next()).ok_or_else(|| unassigned(workload));
        let containers = resources.containers.into_iter().map(|container| machine(Workload::Container(container.id.clone())).map(|on| zirbana::container::Container { on, ..container }));
        let containers = containers.collect::<Result<Vec<_>, _>>()?;
        let daemons = resources.daemons.into_iter().map(|daemon| machine(Workload::Daemon(daemon.id.clone())).map(|on| zirbana::daemon::Daemon { on, ..daemon }));
        let daemons = daemons.collect::<Result<Vec<_>, _>>()?;
        let mut instances = resources
            .instances
            .into_iter()
            .map(|instance| {
                let name = instance.name().clone();
                let form = match instance.placed.form {
                    Hosting::Provider(form) => Hosting::Provider(form),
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
        refused(collisions(&instances, within))?;
        let processes = processes
            .into_iter()
            .map(|run| {
                let workload = Workload::Process(run.process.clone());
                let on = assigned.remove(&workload).and_then(NEBTreeMap::try_from_map).ok_or_else(|| unassigned(workload))?;
                Ok(Run { on, ..run })
            })
            .collect::<Result<Vec<_>, PlanError>>()?;
        let demands = requests.values().chain(proxies.map(|proxy| &proxy.demand)).map(|request| (request.workload.clone(), (request.compute, request.disk))).collect();
        Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes, ingress, private_paths, demands, termination })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Placement<Candidates, Candidates> {
    pub fn schedule(&self, document: &Document, environment: &Environment, evidence: Evidence) -> Result<Schedule, PlanError> {
        let within = Subject::from(&environment.id);
        let installations = self.resources.instances.iter().flat_map(|instance| {
            let installation = instance.postgres_installation().and_then(|installation| installation.map(|installation| installation.parameters(&environment.postgres)).transpose());
            installation.err().into_iter().flat_map(|invalid| invalid.0).map(|invalid| instance.site(&within).refuse(invalid.to_string()))
        });
        refused(installations.collect())?;
        let paths = Routes::new(document, environment, &evidence);
        let retained = self.resources.instances.iter().filter_map(|instance| {
            let Hosting::Provider(form) = &instance.placed.form else { return None };
            let machine = evidence.retained.get(instance.name())?.clone();
            Some(PlacementConflict::Unsuitable {
                workload: Workload::Instance(instance.name().clone()),
                machine,
                reason: format!("its retained data cannot move to {form} without a supported transfer"),
            })
        });
        conflicts(retained)?;
        let requests = self.requests(&evidence, choices, choices);
        let candidates = requests.values().filter(|request| request.proxy).flat_map(|request| request.machines.keys()).collect::<BTreeSet<_>>();
        let names = self.resources.instances.iter().map(Instance::name).collect::<BTreeSet<_>>();
        let proxies = candidates.into_iter().filter_map(|id| {
            let template = front(Some(id.name()), |member| Placed { form: Hosting::Machine { member, on: id.clone() }, major: None, r#move: None }).transpose()?;
            Some(template.and_then(|instance| {
                let name = instance.name();
                (!names.contains(name)).ok_or_else(|| Site::from(service(name)).refuse(format!("the reverse proxy of `{id}` takes this name")))?;
                let workload = Workload::Instance(name.clone());
                let compute = evidence.compute.get(&workload).copied().unwrap_or_default();
                let disk = evidence.disk_bytes.get(&workload).copied().unwrap_or_default();
                Ok((id.clone(), Proxy { instance, demand: Demand { workload, copies: 1, machines: BTreeMap::new(), compute, disk, port: None, ingress: None, transfer: None, proxy: false } }))
            }))
        });
        let (proxies, faults): (BTreeMap<_, _>, Vec<_>) = proxies.partition_result();
        refused(faults)?;
        Ok(Schedule { requests, dependencies: self.dependencies(document)?, evidence, intent: self.clone(), paths, within, proxies })
    }
}

impl<Machines, Processes> Placement<Machines, Processes> {
    #[must_use]
    pub fn applications(&self, document: &Document) -> Applications { Applications::new(document, self.processes.iter().map(|run| &run.process.app)) }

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
                Member::Redis | Member::Valkey => crate::catalog::memory_limit(instance.category),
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
                                            ServiceKind::RelationalDatabase | ServiceKind::Cache | ServiceKind::KeyValue | ServiceKind::ObjectStorage | ServiceKind::Stream | ServiceKind::Queue
                                        );
                                        Some((Workload::Instance(binding.instance.name().clone()), private))
                                    }
                                    Hosting::Provider(_) => None,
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
            let model = Model { requests: &requests, dependencies: &dependencies, evidence, paths: &paths, proxies: &BTreeMap::new(), provisional: false };
            model.admit(|workload| requests.get(workload).into_iter().flat_map(|request| &request.machines).map(|(id, copies)| (id, *copies.start())))
        });
        (paths, admission)
    }
}

fn choices(candidates: &Candidates) -> (usize, BTreeMap<Id<{ Kind::Machine }>, RangeInclusive<usize>>) {
    let bounds = match candidates.replicas {
        Replicas::Every => 1..=1,
        Replicas::Count(count) => 0..=NonZero::<usize>::from(count).get(),
    };
    (candidates.count(), candidates.machines.iter().map(|id| (id.clone(), bounds.clone())).collect())
}
