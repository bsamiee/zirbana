use core::{num::NonZero, ops::RangeInclusive};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, OUTBOX_RELAY};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::values::SettingValue;
use zirbana::volume::Volume;
use zirbana::{hosting::ServiceKind, literal, project::Document};
use zirbana_postgres::installation::Installation;

use self::model::{Eligible, Model};
use self::{solver::Search, workloads::Demand};
use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface, service_memory};
use crate::connection::Bindings;
use crate::dependencies::{Link, Relation};
use crate::errors::{PlacementConflict, require_empty};
use crate::network::Routes;
use crate::placement::{Candidates, Intent, Placement};
use crate::resources::{Resources, Run};
use crate::selection::{Change, Role};
use crate::services::{DeliveryMode, Hosting, Instance, InstancePlacement, MessageBinding, ServicePlacement, ShareKind, collisions, reverse_proxy};

// --- [MODULES] -------------------------------------------------------------------------

mod alternatives;
mod inventory;
mod model;
mod program;
mod solver;
mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: &'placement Address,
    pub copies: usize,
    pub compute: Compute,
}

#[derive(Debug)]
pub struct Admission {
    pub paths: Routes,
    pub result: Result<(), PlanError>,
    pub memory: BTreeMap<Address, Size>,
}

#[derive(Debug)]
pub struct Schedule {
    candidates: Intent,
    gateway: Option<Demand>,
    ports: BTreeMap<(Id<{ Kind::Machine }>, NonZero<u16>), Site>,
    settings: BTreeMap<String, SettingValue>,
    within: Subject,
    change: Change,
    evidence: Evidence,
    paths: Routes,
}

struct Assignment {
    change: Change,
    omitted: BTreeSet<Link>,
    candidates: Workloads,
    solved: Workloads,
    instances: Vec<Instance<InstancePlacement>>,
    termination: Option<TerminationReason>,
}

impl Schedule {
    pub fn eligibility(&self, workload: &Address) -> Result<BTreeMap<Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>>, PlanError> {
        let (workloads, ..) = self.build_workloads(&self.change)?;
        let model = self.model(&workloads);
        let eligible = workloads.requested.get(workload).map(|demand| model.choice(demand));
        let machines = eligible.into_iter().flat_map(|Eligible { feasible, excluded, .. }| {
            let excluded = excluded.into_iter().map(|(machine, (_, conflict))| (machine.clone(), Err(conflict)));
            excluded.chain(feasible.into_iter().map(|(machine, copies)| (machine.clone(), Ok(copies))))
        });
        Ok(machines.collect())
    }

    pub fn solve(&self, mut options: SolveOptions) -> Result<Placement, PlanError> {
        let units = self.candidates.dependencies.units(&self.change);
        match self.assign(self.change.clone(), Search::Optimal, &mut options) {
            Ok(assigned) => self.placement(assigned, BTreeMap::new()),
            Err(PlanError::Conflicts(mut conflicts)) if units.len() > 1 => match self.solve_independent_units(units, None, BTreeMap::new(), &mut options)? {
                (Some(fitting), refused) => match self.assign(fitting.change.clone(), Search::Optimal, &mut options) {
                    Err(PlanError::Interrupted { reason, .. }) => self.placement(Assignment { termination: Some(reason), ..fitting }, refused),
                    best => self.placement(best?, refused),
                },
                (None, refused) => {
                    let further = refused.into_values().flatten().filter(|conflict| !conflicts.contains(conflict)).unique_by(ToString::to_string).collect_vec();
                    conflicts.extend(further);
                    Err(PlanError::Conflicts(conflicts))
                }
            },
            Err(error) => Err(error),
        }
    }

    fn solve_independent_units(
        &self,
        units: BTreeSet<Address>,
        assigned: Option<Assignment>,
        refused: BTreeMap<Address, NEVec<PlacementConflict>>,
        options: &mut SolveOptions,
    ) -> Result<(Option<Assignment>, BTreeMap<Address, NEVec<PlacementConflict>>), PlanError> {
        let tried = units.len();
        let reviewed = units.iter().filter(|unit| refused.is_empty() && self.evidence.reviews(unit)).cloned().collect::<BTreeSet<_>>();
        let singly = units.into_iter().filter(|unit| !reviewed.contains(unit)).map(|unit| BTreeSet::from([unit])).collect_vec();
        let mut groups = core::iter::once(reviewed).filter(|group| !group.is_empty()).chain(singly);
        let (assigned, refused) = groups.try_fold((assigned, refused), |(assigned, mut refused), group| {
            let chosen = group.iter().chain(assigned.iter().flat_map(|assigned| &assigned.change.chosen).flatten()).cloned().collect();
            let earlier = group.iter().find_map(|unit| refused.remove(unit));
            match self.assign(Change { chosen: NEBTreeSet::try_from_set(chosen), ..self.change }, Search::Feasible, options) {
                Ok(together) => Ok::<_, PlanError>((Some(together), refused)),
                Err(error) => {
                    let conflicts = assignment_conflicts(error, earlier)?;
                    refused.extend(group.into_iter().map(|unit| (unit, conflicts.clone())));
                    Ok((assigned, refused))
                }
            }
        })?;
        if refused.is_empty() || refused.len() == tried { Ok((assigned, refused)) } else { self.solve_independent_units(refused.keys().cloned().collect(), assigned, refused, options) }
    }

    const fn model<'model>(&'model self, workloads: &'model Workloads) -> Model<'model> { Model { workloads, evidence: &self.evidence, paths: &self.paths, ports: &self.ports } }

    fn build_workloads(&self, change: &Change) -> Result<(Workloads, Vec<Instance<InstancePlacement<Candidates>>>, BTreeSet<Link>), PlanError> {
        let (candidates, evidence) = (&self.candidates, &self.evidence);
        let (selection, present) = (candidates.dependencies.select(change, evidence)?, candidates.dependencies.present(evidence));
        let brings = |address: &Address| !change.removed && selection.role(address) == Some(Role::Included);
        let stays = |address: &Address| match selection.role(address) {
            Some(Role::Included) => !change.removed,
            Some(Role::Required) => true,
            Some(Role::Affected) | None => present.contains(address),
        };
        let mut omitted = BTreeSet::new();
        let instances = candidates.resources.instances.iter().filter(|instance| stays(&instance.address())).cloned().map(|mut instance| {
            instance.shares.retain(|share| stays(&share.owner));
            for share in instance.shares.iter_mut().filter(|share| !brings(&share.owner)) {
                if let ShareKind::Database { queues, streams, .. } = &mut share.kind
                    && let Some(recorded) = evidence.messages.get(&share.owner)
                {
                    let absent = |message: &MessageBinding| !(recorded.contains(&message.native_name) || matches!(message.delivery, DeliveryMode::Stored { .. }) && brings(&message.name));
                    let removed = queues.extract_if(.., absent).chain(streams.extract_if(.., absent));
                    omitted.extend(removed.filter_map(|message| Link::message(&share.owner, &message)));
                }
            }
            instance
        });
        let instances = instances.collect_vec();
        let needed = instances.iter().filter(|instance| !change.removed && matches!(selection.role(&instance.address()), Some(Role::Included | Role::Required)));
        require_empty(needed.flat_map(|instance| self.service_conflicts(instance))).map_err(PlanError::Conflicts)?;

        let demands = candidates.demands(stays).map(|demand| (demand.workload.clone(), demand));
        let (covered, mut others): (BTreeMap<_, _>, BTreeMap<_, _>) = demands.partition(|(workload, _)| selection.role(workload) == Some(Role::Included));
        let running = evidence.hosts();
        let required = |workload: &Address| !change.removed && selection.role(workload) == Some(Role::Required);
        let volumes = others.values().filter(|demand| demand.workload.kind() == Kind::Volume && required(&demand.workload));
        let misplaced = volumes.filter_map(|demand| {
            let machine = running.get(&demand.workload)?.keys().find(|machine| !demand.machines.contains_key(*machine))?;
            Some(PlacementConflict::Unsuitable {
                workload: demand.workload.clone(),
                machine: machine.name().clone(),
                reason: "its recorded machine is outside the volume's placement. Include the volume and its consumers to move it".to_owned(),
            })
        });
        require_empty(misplaced).map_err(PlanError::Conflicts)?;
        let current = running.iter().filter(|(workload, _)| !covered.contains_key(*workload)).map(|(workload, hosts)| {
            let demand = Demand::current(workload, others.remove(workload), evidence);
            (workload.clone(), demand.assigned(hosts.clone()))
        });
        let current = current.chain(self.gateway.iter().map(|gateway| (gateway.workload.clone(), gateway.clone()))).collect();
        let (requested, conflicts): (BTreeMap<_, _>, Vec<_>) =
            covered.into_iter().filter(|_| !change.removed).map(|(workload, demand)| demand.requested(evidence).reviewed(evidence).map(|demand| (workload, demand))).partition_result();
        require_empty(conflicts).map_err(PlanError::Conflicts)?;
        let workloads = Workloads { requested, current, inactive: others, prerequisites: candidates.prerequisites(stays, brings, &omitted) };
        workloads.locate(required)?;
        require_empty(self.outbox_conflicts(&instances, &workloads, brings)).map_err(PlanError::Conflicts)?;
        Ok((workloads.apportion_memory(evidence, &running), instances, omitted))
    }

    fn outbox_conflicts(&self, instances: &[Instance<InstancePlacement<Candidates>>], workloads: &Workloads, brings: impl Fn(&Address) -> bool) -> Vec<PlacementConflict> {
        let homes = Bindings::new(instances);
        let sent = instances.iter().flat_map(|instance| {
            let sending = instance.shares.iter().filter(|share| !brings(&share.owner)).flat_map(|share| share.kind.messages().map(move |message| (share, message)));
            sending.filter(|(_, message)| matches!(message.delivery, DeliveryMode::Forwarded(_)) && brings(&message.name)).map(move |(share, message)| (instance, &share.owner, message))
        });
        let sent = sent.collect_vec();
        let parted = sent.iter().filter_map(|&(instance, sender, message)| {
            let (machine, (server, home)) = (workloads.machine(&instance.address())?, homes.work_database(&message.name)?);
            let is_beside = workloads.get(&server.address()).is_some_and(|demand| demand.machines.contains_key(&machine));
            let is_sender = |owner: &Address| sent.iter().any(|(_, other, sent)| *other == owner && sent.name == message.name);
            let holder = self.evidence.messages.iter().find(|(owner, messages)| **owner != home.owner && messages.contains(&message.native_name) && !is_sender(owner));
            (!is_beside).then(|| PlacementConflict::Parted {
                queue: message.name.clone(),
                sender: sender.clone(),
                machine: machine.name().clone(),
                before: holder.map(|(owner, _)| owner.clone()),
                after: home.owner.clone(),
            })
        });
        parted.collect()
    }

    fn service_conflicts(&self, instance: &Instance<InstancePlacement<Candidates>>) -> Vec<PlacementConflict> {
        let installed = self.evidence.installed.get(instance.name());
        let settled = |requested: Installation| match installed {
            Some(_) => requested.preserving(installed),
            None => Ok(requested),
        };
        let requested = instance.postgres_installation();
        let set = requested.and_then(|requested| requested.map(|requested| settled(requested).and_then(|installation| installation.parameters(&instance.settings))).transpose());
        let invalid = set.err().into_iter().flat_map(|invalid| invalid.0).map(|invalid| {
            let value = instance.settings.get(&invalid.name);
            let default = self.settings.iter().find(|(name, default)| name.eq_ignore_ascii_case(&invalid.name) && value == Some(*default));
            let site = default.map_or_else(|| instance.site(&self.within), |(name, _)| Site::from(self.within.clone()).keys(&["postgres", name]));
            PlacementConflict::Invalid(site.refuse(invalid.to_string()))
        });
        let stored = instance.placed.provider().zip(self.evidence.retained.get(&instance.address())).map(|(offering, machine)| PlacementConflict::Unsuitable {
            workload: instance.address(),
            machine: machine.clone(),
            reason: format!("its retained data cannot move to {offering} without a supported transfer"),
        });
        invalid.chain(stored).collect()
    }

    fn assign(&self, change: Change, search: Search, options: &mut SolveOptions) -> Result<Assignment, PlanError> {
        let (candidates, instances, omitted) = self.build_workloads(&change)?;
        let (solved, termination) = self.model(&candidates).solve(search, options)?;
        let mut instances = instances.into_iter().filter_map(|instance| instance.assigned(|address| solved.machine(address))).collect_vec();
        let storing = instances.iter().filter(|instance| is_proxied(instance)).filter_map(|instance| instance.placed.machine()).collect::<BTreeSet<_>>();
        let proxies = storing.into_iter().map(|on| reverse_proxy(Some(on.name()), |engine| InstancePlacement { hosting: Hosting::Machine { engine, on: on.clone() }, major: None })).collect_vec();
        instances.extend(proxies);
        require_empty(collisions(&instances, &self.within)).map_err(PlanError::Refused)?;
        Ok(Assignment { change, omitted, candidates, solved, instances, termination })
    }

    fn placement(&self, Assignment { change, omitted, candidates, solved, instances, termination }: Assignment, refused: BTreeMap<Address, NEVec<PlacementConflict>>) -> Result<Placement, PlanError> {
        let choices = self.model(&candidates).choices(&solved);
        let mut workloads = Workloads { inactive: candidates.inactive, ..solved };
        let proxies = instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy).filter_map(|proxy| Some((proxy.address(), proxy.placed.machine()?))).collect_vec();
        workloads.requested.values_mut().chain(workloads.current.values_mut()).for_each(|demand| demand.proxy_bytes = 0);
        for (proxy, on) in &proxies {
            let compute = Compute { memory: service_memory(ServiceKind::ReverseProxy, ServiceEngine::Traefik), .. };
            let demand = Demand { compute, ..Demand::pinned(proxy.clone(), on) };
            match workloads.current.get_mut(proxy) {
                Some(current) => *current = demand,
                None => workloads.requested.extend([(proxy.clone(), demand)]),
            }
        }

        let Resources { containers, daemons, volumes, .. } = &self.candidates.resources;
        let containers = containers.iter().filter_map(|container| Some(Container { on: workloads.machine(&(&container.id).into())?, ..container.clone() })).collect();
        let daemons = daemons.iter().filter_map(|daemon| Some(Daemon { on: workloads.machine(&(&daemon.id).into())?, ..daemon.clone() })).collect();
        let volumes = volumes.iter().filter_map(|volume| Some(Volume { on: workloads.machine(&(&volume.id).into())?, ..volume.clone() })).collect();
        let processes = self.candidates.processes.iter().filter_map(|run| {
            let on = workloads.hosts(&(&run.process).into()).filter_map(|(machine, copies)| Some((machine.clone(), copies.try_into().ok()?))).collect();
            Some(Run { on: NEBTreeMap::try_from_map(on)?, ..run.clone() })
        });
        let processes = processes.collect();
        let routes = self.candidates.routes.iter().filter(|routed| routed.route.target.declared().is_none_or(|workload| workloads.get(workload).is_some())).cloned().collect();

        let mut dependencies = self.candidates.dependencies.clone();
        omitted.into_iter().for_each(|link| _ = dependencies.links.remove(&link));
        let fronted = instances.iter().filter(|instance| is_proxied(instance)).cartesian_product(&proxies).filter(|(instance, (_, on))| instance.placed.machine() == Some(*on));
        let fronted = fronted.map(|(instance, (proxy, _))| Link::new(instance.address(), Relation::Configures, proxy.clone()));
        let running = workloads.demands().flat_map(|demand| demand.hosts().map(|(machine, _)| Link::new(demand.workload.clone(), Relation::RunsOn, machine)));
        let relayed = instances.iter().filter_map(|instance| Some((instance, instance.placed.machine()?))).flat_map(|(instance, on)| {
            let messaging = instance.shares.iter().filter(|share| share.kind.messages().next().is_some());
            messaging.map(move |share| Link::new(share.owner.clone(), Relation::Configures, Address::from(on).child(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))))
        });
        dependencies.links.extend(fronted.chain(running).chain(relayed));
        let (selection, paths) = (dependencies.select(&change, &self.evidence)?, self.paths.clone().selected(&workloads.connections().collect()));
        let (resources, ingress) = (Resources { containers, daemons, instances, volumes }, self.candidates.ingress.clone());
        Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused, choices, paths, termination, workloads })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    #[must_use]
    pub fn schedule(&self, document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Schedule {
        let mut candidates = self.clone();
        let extending = self.resources.instances.iter().filter_map(|instance| Some((instance, evidence.installed.get(instance.name())?))).flat_map(|(instance, installed)| {
            let changes = move |requested: Installation| requested.preserving(Some(installed)).as_ref() != Ok(installed);
            let extending = instance.shares.iter().filter(move |share| share.installation().is_ok_and(changes));
            extending.map(|share| Link::new(share.owner.clone(), Relation::Configures, instance.address()))
        });
        candidates.dependencies.links.extend(extending);
        let gateway = environment.ingress.as_ref().map(|ingress| {
            let compute = Compute { memory: service_memory(ServiceKind::ReverseProxy, ServiceEngine::Traefik), .. };
            Demand { compute, elastic: compute.memory, ..Demand::pinned((&ingress.machine).into(), &ingress.machine) }
        });
        let (paths, ports) = (Routes::new(document, environment, &evidence, true), environment.reserved_ports(&self.routes).collect());
        Schedule { candidates, gateway, ports, settings: environment.postgres.clone(), within: Subject::from(&environment.id), change, evidence, paths }
    }
}

impl Placement {
    pub fn allocations(&self) -> impl Iterator<Item = Allocation<'_>> {
        self.workloads.demands().flat_map(|demand| demand.hosts().map(|(machine, copies)| Allocation { machine, workload: &demand.workload, copies, compute: demand.compute_on(machine) }))
    }

    #[must_use]
    pub fn admit(&self, document: &Document, environment: &Environment, evidence: &Evidence) -> Admission {
        let (paths, ports) = (Routes::new(document, environment, evidence, false), environment.reserved_ports(&self.routes).collect());
        let workloads = self.workloads.observed(evidence);
        let required = |address: &Address| self.selection.role(address) == Some(Role::Required);
        let result = workloads.locate(required).and_then(|()| Model { workloads: &workloads, evidence, paths: &paths, ports: &ports }.admit());
        let memory = self.resources.instances.iter().filter_map(|instance| {
            let capacity = evidence.machines.get(instance.placed.machine()?.name())?.service_capacity();
            Some((instance.address(), self.budget(instance, &workloads, capacity)?))
        });
        Admission { paths, result, memory: memory.collect() }
    }
}

fn is_proxied<P>(instance: &Instance<P>) -> bool { interface(instance.category).routing == Routing::Proxied }

fn assignment_conflicts(error: PlanError, earlier: Option<NEVec<PlacementConflict>>) -> Result<NEVec<PlacementConflict>, PlanError> {
    match error {
        PlanError::Conflicts(conflicts) => Ok(conflicts),
        PlanError::Refused(refusals) => Ok(refusals.into_nonempty_iter().map(PlacementConflict::Invalid).collect()),
        PlanError::Interrupted { reason, .. } => {
            let untried = PlacementConflict::Untried(reason);
            let earlier = earlier.into_iter().flatten().filter(|conflict| *conflict != untried).collect();
            Ok(NEVec::from((untried, earlier)))
        }
        error @ (PlanError::Unbound { .. } | PlanError::Unconnected { .. } | PlanError::Unissued { .. } | PlanError::Solver(_)) => Err(error),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use alternatives::{Choice, Goal, Passed};
pub use inventory::{Compute, Evidence, FailureDomain, Limits, Price, Quota, Resource};
pub(crate) use workloads::Workloads;
