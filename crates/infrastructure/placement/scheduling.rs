use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use nonempty_collections::{NEBTreeMap, NEVec};
use zirbana::app::process::Once;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Owner};

use self::model::{Connectivity, Demand, Model, Prerequisite, Proxy, Workloads};
use crate::PlanError;
use crate::catalog::{Routing, interface, memory_limit};
use crate::dependencies::{Address, Relation};
use crate::errors::{PlacementConflict, none, service};
use crate::network::Routes;
use crate::placement::{Candidates, Placement, Replicas};
use crate::resources::{Resources, Run};
use crate::selection::{Operation, Role, Selection};
use crate::services::{Hosting, Instance, InstancePlacement, collisions, reverse_proxy};

// --- [MODULES] -------------------------------------------------------------------------

mod applications;
mod evidence;
pub(crate) mod model;
mod solver;

pub use applications::Applications;
pub use evidence::{Compute, Evidence, FailureDomain, Limits, Price, Quota, Resource, Workload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: Workload,
    pub copies: usize,
    pub compute: Compute,
    pub disk_bytes: u64,
}

#[derive(Debug)]
pub struct Schedule {
    workloads: Workloads,
    evidence: Evidence,
    intent: Placement<Candidates, Candidates>,
    paths: Routes,
    within: Subject,
    proxies: BTreeMap<Id<{ Kind::Machine }>, Proxy>,
}

impl Schedule {
    pub fn eligibility(&self, workload: &Workload) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>)> {
        let component = self.workloads.requested.keys().collect();
        let reachable = self.model().eligible_component(&component).remove(workload);
        self.workloads.requested.get(workload).into_iter().flat_map(|request| request.machines.keys()).filter_map(move |machine| {
            let eligible = reachable.as_ref()?;
            let result = match eligible.active.get(machine) {
                Some(bounds) => Ok(bounds.clone()),
                None => Err(eligible.omitted.iter().find_map(|(_, error)| (error.machine() == Some(machine.name())).then(|| error.clone()))?),
            };
            Some((machine, result))
        })
    }

    const fn model(&self) -> Model<'_> { Model { workloads: &self.workloads, evidence: &self.evidence, paths: &self.paths, proxies: &self.proxies, provisional: true } }

    pub fn solve(&self, options: SolveOptions) -> Result<Placement, PlanError> {
        let Workloads { requested, held, prerequisites } = &self.workloads;
        let (mut assigned, termination) = self.model().solve(options)?;
        none(requested.keys().filter(|workload| !assigned.contains_key(workload)).cloned()).map_err(|missing| PlanError::Conflicts(NEVec::new(PlacementConflict::Joint(missing))))?;
        assigned.extend(held.values().map(|demand| (demand.workload.clone(), demand.hosts().map(|(machine, copies)| (machine.clone(), copies)).collect())));

        let Placement { resources, processes, routes, ingress, .. } = self.intent.clone();
        let machine = |workload: &Workload| assigned.get(workload)?.keys().next().cloned();
        let containers = resources.containers.into_iter().filter_map(|container| Some(Container { on: machine(&Workload::Container(container.id.clone()))?, ..container }));
        let daemons = resources.daemons.into_iter().filter_map(|daemon| Some(Daemon { on: machine(&Workload::Daemon(daemon.id.clone()))?, ..daemon }));
        let instances = resources.instances.into_iter().filter_map(|instance| {
            let hosting = match instance.placed.hosting {
                Hosting::Provider(offering) => Hosting::Provider(offering),
                Hosting::Machine { engine, .. } => Hosting::Machine { engine, on: machine(&Workload::Instance(instance.name().clone()))? },
            };
            Some(Instance { placed: InstancePlacement { hosting, ..instance.placed }, ..instance })
        });
        let processes = processes.into_iter().filter_map(|run| {
            let on = NEBTreeMap::try_from_map(assigned.get(&Workload::Process(run.process.clone()))?.clone())?;
            Some(Run { on, ..run })
        });
        let mut instances = instances.collect_vec();
        let storage = instances.iter().filter(|instance| matches!(interface(instance.category).routing, Routing::Proxied)).filter_map(|instance| match &instance.placed.hosting {
            Hosting::Machine { on, .. } => self.proxies.get(on),
            Hosting::Provider(_) => None,
        });
        let proxies = storage.unique_by(|proxy| proxy.instance.name()).collect_vec();
        instances.extend(proxies.iter().map(|proxy| proxy.instance.clone()));
        none(collisions(&instances, &self.within)).map_err(PlanError::Refused)?;

        let gateway = requested.values().chain(held.values()).filter_map(|demand| Some((demand.ingress.as_ref()?, assigned.get(&demand.workload)?)));
        let gateway = gateway.flat_map(|(source, machines)| machines.keys().map(move |destination| (source, destination)));
        let private = prerequisites.iter().filter(|edge| edge.connectivity == Connectivity::PrivateRoute);
        let private = private.filter_map(|edge| Some((assigned.get(&edge.workload)?, assigned.get(&edge.target)?))).flat_map(|(sources, targets)| sources.keys().cartesian_product(targets.keys()));
        let paths = self.paths.clone().selected(&gateway.chain(private).collect());
        let requested = requested.values().filter_map(|demand| Some((demand, assigned.get(&demand.workload)?))).map(|(demand, hosts)| demand.clone().assigned(hosts.clone()));
        let fronting = proxies.iter().filter(|proxy| !held.contains_key(&proxy.demand.workload)).map(|proxy| proxy.demand.clone());
        let requested = requested.chain(fronting).map(|demand| (demand.workload.clone(), demand)).collect();
        let routes = routes.into_iter().filter(|routed| Workload::routed(&routed.route.target).is_none_or(|target| assigned.contains_key(&target))).collect();
        Ok(Placement {
            resources: Resources { containers: containers.collect(), daemons: daemons.collect(), instances },
            processes: processes.collect(),
            routes,
            ingress,
            paths,
            workloads: Workloads { requested, held: held.clone(), prerequisites: prerequisites.clone() },
            termination,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Placement<Candidates, Candidates> {
    pub fn schedule(&self, document: &Document, environment: &Environment, evidence: Evidence, selection: Option<&Selection>) -> Result<Schedule, PlanError> {
        let within = Subject::from(&environment.id);
        let removes = selection.is_some_and(|selection| selection.operation == Operation::Remove);
        let used = self.resources.instances.iter().filter(|instance| !removes && selection.is_none_or(|selection| selection.needs(instance.name())));
        let installations = used.clone().flat_map(|instance| {
            let installation = instance.postgres_installation().and_then(|installation| installation.map(|installation| installation.parameters(&environment.postgres)).transpose());
            installation.err().into_iter().flat_map(|invalid| invalid.0).map(|invalid| instance.site(&within).refuse(invalid.to_string()))
        });
        none(installations).map_err(PlanError::Refused)?;
        let stranded = used.filter_map(|instance| {
            let Hosting::Provider(offering) = &instance.placed.hosting else { return None };
            let (workload, machine) = (Workload::Instance(instance.name().clone()), evidence.retained.get(instance.name())?.clone());
            Some(PlacementConflict::Unsuitable { workload, machine, reason: format!("its retained data cannot move to {offering} without a supported transfer") })
        });
        none(stranded).map_err(PlanError::Conflicts)?;

        let prerequisites = self.prerequisites(document);
        let (requested, neighbors): (Vec<_>, Vec<_>) = self.demands().partition(|demand| selection.is_none_or(|selection| selection.role(demand.workload.clone()) == Some(Role::Included)));
        let requested = requested.into_iter().filter(|_| !removes).map(|demand| (demand.workload.clone(), demand.observed(&evidence))).collect::<BTreeMap<_, _>>();
        let neighbors = neighbors.into_iter().filter_map(|demand| {
            let (hosts, compute) = (evidence.hosts(&demand.workload), evidence.compute.get(&demand.workload).copied().unwrap_or(demand.compute));
            (!hosts.is_empty()).then(|| (demand.workload.clone(), Demand { compute, log_bytes: 0, ..demand }.assigned(hosts)))
        });
        let mut held = neighbors.collect::<BTreeMap<_, _>>();
        let absent = prerequisites.iter().filter(|edge| requested.contains_key(&edge.workload) && !requested.contains_key(&edge.target) && !held.contains_key(&edge.target));
        none(absent.map(|edge| PlacementConflict::Absent { workload: edge.target.clone(), consumer: edge.workload.clone() })).map_err(PlanError::Conflicts)?;

        let names = self.resources.instances.iter().map(Instance::name).collect::<BTreeSet<_>>();
        let fronted = requested.values().chain(held.values()).filter(|demand| demand.proxied).flat_map(|demand| demand.machines.keys()).unique();
        let proxies = fronted.map(|machine| {
            let instance = reverse_proxy(Some(machine.name()), |engine| InstancePlacement { hosting: Hosting::Machine { engine, on: machine.clone() }, major: None, r#move: None })?;
            let name = instance.name();
            (!names.contains(name)).ok_or_else(|| Site::from(service(name)).refuse(format!("the reverse proxy of `{machine}` takes this name")))?;
            let demand = Demand { workload: Workload::Instance(name.clone()), copies: 1, machines: BTreeMap::from([(machine.clone(), 1..=1)]), .. }.observed(&evidence);
            Ok((machine.clone(), Proxy { instance, demand }))
        });
        let (proxies, refused): (BTreeMap<_, _>, Vec<_>) = proxies.partition_result();
        none(refused).map_err(PlanError::Refused)?;
        let fronting =
            held.values().filter(|demand| demand.proxied).flat_map(|demand| demand.machines.keys()).filter_map(|machine| proxies.get(machine)).map(|proxy| proxy.demand.clone()).collect_vec();
        held.extend(fronting.into_iter().map(|demand| (demand.workload.clone(), demand)));
        let paths = Routes::new(document, environment, &evidence);
        Ok(Schedule { workloads: Workloads { requested, held, prerequisites }, evidence, intent: self.clone(), paths, within, proxies })
    }

    fn demands(&self) -> impl Iterator<Item = Demand> {
        let spread = |workload, on: &Candidates| {
            let bounds = match on.replicas {
                Replicas::Every => 1..=1,
                Replicas::Count(_) => 0..=on.count(),
            };
            Demand { workload, copies: on.count(), machines: on.machines.iter().map(|machine| (machine.clone(), bounds.clone())).collect(), .. }
        };
        let routed = self.routes.iter().filter_map(|routed| Workload::routed(&routed.route.target)).collect::<BTreeSet<_>>();
        let processes = self.processes.iter().map(move |run| Demand {
            compute: Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus },
            port: run.published,
            ..spread(Workload::Process(run.process.clone()), &run.on)
        });
        let containers = self.resources.containers.iter().map(move |container| Demand {
            log_bytes: container.logs.max_size.0.get().saturating_mul(container.logs.max_files.get().into()),
            ..spread(Workload::Container(container.id.clone()), &container.on)
        });
        let daemons = self
            .resources
            .daemons
            .iter()
            .map(move |daemon| Demand { compute: Compute { cpus: daemon.limits.cpus, memory: daemon.limits.memory, .. }, ..spread(Workload::Daemon(daemon.id.clone()), &daemon.on) });
        let instances = self.resources.instances.iter().filter_map(move |instance| {
            let Hosting::Machine { engine: _, on } = &instance.placed.hosting else { return None };
            let proxied = matches!(interface(instance.category).routing, Routing::Proxied);
            Some(Demand { compute: Compute { memory: memory_limit(instance.category), .. }, transfer: instance.placed.r#move, proxied, ..spread(Workload::Instance(instance.name().clone()), on) })
        });
        processes.chain(containers).chain(daemons).chain(instances).map(move |demand| match self.ingress.as_ref().filter(|_| routed.contains(&demand.workload)) {
            Some(machine) => Demand { port: None, ingress: Some(machine.clone()), ..demand },
            None => demand,
        })
    }

    fn prerequisites(&self, document: &Document) -> BTreeSet<Prerequisite> {
        let dependencies = self.dependencies(document);
        let providers = dependencies.links().iter().filter(|link| matches!(link.relation, Relation::StoredIn | Relation::ServedBy)).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
        let server = |resource| match core::iter::successors(Some(resource), |address| providers.get(address).copied()).last() {
            Some(Address::Workload(server @ Workload::Instance(_))) => Some(server),
            _ => None,
        };
        let hosted = self.demands().map(|demand| demand.workload).collect::<BTreeSet<_>>();
        let public = self.resources.instances.iter().filter(|instance| instance.category == ServiceKind::Identity).map(|instance| Workload::Instance(instance.name().clone())).collect::<BTreeSet<_>>();
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (Address::from(run.process.app.clone()), [run])));
        let edges = dependencies.links().iter().flat_map(|link| {
            let running = runs.get(&link.from).into_iter().flatten();
            match (link.relation, &link.from, &link.to) {
                (Relation::Requests | Relation::SendsTo, _, Address::Resource(owner)) => running
                    .zip(core::iter::repeat(server(&link.to)))
                    .filter_map(|(run, target)| {
                        let target = target?;
                        let seeds = matches!((&run.once, owner), (Once::Seed { database }, Owner::App { key, .. }) if database == key);
                        let connectivity = if seeds || public.contains(target) { Connectivity::Colocated } else { Connectivity::PrivateRoute };
                        Some(Prerequisite { workload: Workload::Process(run.process.clone()), target: target.clone(), connectivity })
                    })
                    .collect_vec(),
                (Relation::Calls, _, Address::Workload(target)) =>
                    running.map(|run| Prerequisite { workload: Workload::Process(run.process.clone()), target: target.clone(), connectivity: Connectivity::Colocated }).collect(),
                (Relation::StartsAfter, Address::Workload(workload), Address::Workload(target)) =>
                    vec![Prerequisite { workload: workload.clone(), target: target.clone(), connectivity: Connectivity::Colocated }],
                (Relation::ForwardsTo, Address::Workload(workload), _) =>
                    server(&link.to).map(|target| Prerequisite { workload: workload.clone(), target: target.clone(), connectivity: Connectivity::Colocated }).into_iter().collect(),
                _ => Vec::new(),
            }
        });
        edges.filter(|edge| edge.workload != edge.target && hosted.contains(&edge.workload) && hosted.contains(&edge.target)).collect()
    }
}

impl Placement {
    pub fn allocations(&self) -> impl Iterator<Item = Allocation<'_>> {
        self.workloads.requested.values().chain(self.workloads.held.values()).flat_map(|demand| {
            demand.hosts().map(|(machine, copies)| Allocation { machine, workload: demand.workload.clone(), copies: copies.get(), compute: demand.compute, disk_bytes: demand.amount(Resource::Disk) })
        })
    }

    pub fn admit(&self, document: &Document, environment: &Environment, evidence: &Evidence) -> (Routes, Result<(), PlanError>) {
        let paths = Routes::new(document, environment, evidence);
        let requested = self.workloads.requested.iter().map(|(workload, demand)| (workload.clone(), demand.clone().observed(evidence))).collect();
        let workloads = Workloads { requested, ..self.workloads.clone() };
        let assigned = workloads.requested.values().chain(workloads.held.values()).map(|demand| (demand.workload.clone(), demand.hosts().map(|(machine, copies)| (machine.clone(), copies)).collect()));
        let admission = Model { workloads: &workloads, evidence, paths: &paths, proxies: &BTreeMap::new(), provisional: false }.admit(&assigned.collect());
        (paths, admission)
    }
}
