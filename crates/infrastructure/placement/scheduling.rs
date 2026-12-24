use core::iter;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::{SolveOptions, TerminationReason};
use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec};
use zirbana::app::process::Once;
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::postgres::Setting;

use self::model::{Demand, Model, Prerequisite, Workloads};
use crate::PlanError;
use crate::address::Address;
use crate::catalog::{Routing, interface, memory_limit};
use crate::dependencies::{Link, Relation};
use crate::errors::{PlacementConflict, none};
use crate::network::Routes;
use crate::placement::{Candidates, Placement, Replicas, target};
use crate::postgres::Installation;
use crate::resources::{Resources, Run};
use crate::selection::{Change, Role};
use crate::services::{Hosting, Instance, InstancePlacement, ServicePlacement, collisions, reverse_proxy};

// --- [MODULES] -------------------------------------------------------------------------

mod evidence;
pub(crate) mod model;
mod solver;

pub use evidence::{Compute, Evidence, FailureDomain, Limits, Price, Quota, Resource};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: &'placement Address,
    pub copies: usize,
    pub compute: Compute,
}

struct Attempt {
    change: Change,
    instances: Vec<Instance<InstancePlacement<Candidates>>>,
    workloads: Workloads,
}

#[derive(Debug)]
pub struct Schedule {
    candidates: Placement<Candidates, Candidates>,
    settings: BTreeMap<String, Setting>,
    within: Subject,
    change: Change,
    evidence: Evidence,
    paths: Routes,
}

impl Schedule {
    pub fn eligibility(&self, workload: &Address) -> Result<BTreeMap<Id<{ Kind::Machine }>, Result<RangeInclusive<usize>, PlacementConflict>>, PlanError> {
        let attempt = self.attempt(self.change.clone())?;
        let choice = attempt.workloads.requested.get(workload).map(|demand| self.model(&attempt.workloads).choice(demand));
        let hosts = choice.into_iter().flat_map(|choice| {
            let omitted = choice.omitted.into_iter().filter_map(|(_, conflict)| Some((Id::try_from(conflict.machine()?.clone()).ok()?, Err(conflict))));
            omitted.chain(choice.active.into_iter().map(|(machine, copies)| (machine.clone(), Ok(copies)))).collect_vec()
        });
        Ok(hosts.collect())
    }

    pub fn solve(&self, mut options: SolveOptions) -> Result<Placement, PlanError> {
        match self.solved(self.change.clone(), &mut options) {
            Err(PlanError::Conflicts(conflicts)) => {
                let (accepted, refused) = self.separately(&self.candidates.dependencies.units(&self.change), BTreeSet::new(), &mut options)?;
                let accepted = NEBTreeSet::try_from_set(accepted).ok_or(PlanError::Conflicts(conflicts))?;
                let (attempt, termination) = self.solved(Change { chosen: Some(accepted), ..self.change }, &mut options)?;
                Ok(Placement { refused, termination, ..self.placement(attempt)? })
            }
            solved => {
                let (attempt, termination) = solved?;
                Ok(Placement { termination, ..self.placement(attempt)? })
            }
        }
    }

    fn separately<'unit>(
        &self,
        units: impl IntoIterator<Item = &'unit Address>,
        accepted: BTreeSet<Address>,
        options: &mut SolveOptions,
    ) -> Result<(BTreeSet<Address>, BTreeMap<Address, NEVec<PlacementConflict>>), PlanError> {
        let before = accepted.len();
        let (together, refused) = units.into_iter().try_fold((accepted, BTreeMap::new()), |(accepted, mut refused), unit| {
            let together = accepted.iter().chain([unit]).cloned().collect::<BTreeSet<_>>();
            match self.solved(Change { chosen: NEBTreeSet::try_from_set(together.clone()), ..self.change }, options) {
                Err(PlanError::Conflicts(conflicts)) => {
                    refused.insert(unit.clone(), conflicts);
                    Ok((accepted, refused))
                }
                solved => solved.map(|_| (together, refused)),
            }
        })?;
        if refused.is_empty() || together.len() == before { Ok((together, refused)) } else { self.separately(&refused.into_keys().collect_vec(), together, options) }
    }

    const fn model<'model>(&'model self, workloads: &'model Workloads) -> Model<'model> { Model { workloads, evidence: &self.evidence, paths: &self.paths, provisional: true } }

    fn solved(&self, change: Change, options: &mut SolveOptions) -> Result<(Attempt, Option<TerminationReason>), PlanError> {
        let attempt = self.attempt(change)?;
        let (workloads, termination) = self.model(&attempt.workloads).solve(options)?;
        Ok((Attempt { workloads, ..attempt }, termination))
    }

    fn attempt(&self, change: Change) -> Result<Attempt, PlanError> {
        let (candidates, evidence) = (&self.candidates, &self.evidence);
        let selection = candidates.dependencies.select(&change, evidence)?;
        let present = candidates.dependencies.present(evidence);
        let kept = |address: &Address| match selection.role(address) {
            Some(Role::Included) => !change.removed,
            Some(Role::Required) => true,
            Some(Role::Affected) | None => present.contains(address),
        };
        let instances = candidates.resources.instances.iter().filter(|instance| kept(&instance.address()));
        let instances = instances.map(|instance| Instance { shares: instance.shares.iter().filter(|share| kept(&(&share.owner).into())).cloned().collect(), ..instance.clone() }).collect_vec();
        let needed = instances.iter().filter(|instance| !change.removed && selection.needs(&instance.address()));
        none(needed.flat_map(|instance| self.faults(instance))).map_err(PlanError::Conflicts)?;

        let demands = candidates.demands().map(|demand| (demand.workload.clone(), demand));
        let (covered, mut others): (BTreeMap<_, _>, BTreeMap<_, _>) = demands.partition(|(workload, _)| selection.role(workload) == Some(Role::Included));
        let neighbors = evidence.hosts().filter(|(workload, _)| !covered.contains_key(workload));
        let held = neighbors.map(|(workload, hosts)| {
            let demand = others.remove(&workload).unwrap_or_else(|| Demand { workload: workload.clone(), copies: 0, machines: BTreeMap::new(), .. });
            let compute = evidence.compute.get(&workload).copied().unwrap_or(Compute { disk_bytes: 0, ..demand.compute });
            (workload, Demand { compute, ..demand }.assigned(hosts))
        });
        let gateway = candidates.ingress.iter().filter(|machine| evidence.machines.get(machine.name()).is_some_and(|limits| limits.available));
        let held = held.chain(gateway.map(|machine| (machine.into(), Demand::pinned(machine.into(), machine)))).collect();
        let requested = covered.into_iter().filter(|_| !change.removed).map(|(workload, demand)| (workload, demand.observed(evidence))).collect();
        Ok(Attempt { change, instances, workloads: Workloads { requested, held, prerequisites: candidates.prerequisites() } })
    }

    fn faults(&self, instance: &Instance<InstancePlacement<Candidates>>) -> Vec<PlacementConflict> {
        let installation = instance.postgres_installation().and_then(|installation| installation.map(|installation| installation.parameters(&self.settings)).transpose());
        let invalid = installation.err().into_iter().flat_map(|invalid| invalid.0).map(|invalid| PlacementConflict::Invalid(instance.site(&self.within).refuse(invalid.to_string())));
        let stored = instance.placed.provider().zip(self.evidence.retained.get(instance.name())).map(|(offering, machine)| PlacementConflict::Unsuitable {
            workload: instance.address(),
            machine: machine.clone(),
            reason: format!("its retained data cannot move to {offering} without a supported transfer"),
        });
        invalid.chain(stored).collect()
    }

    fn placement(&self, Attempt { change, instances, mut workloads }: Attempt) -> Result<Placement, PlanError> {
        let Placement { resources: Resources { containers, daemons, .. }, processes, mut routes, ingress, mut dependencies, .. } = self.candidates.clone();
        let mut instances = instances.into_iter().filter_map(|instance| instance.assigned(|name| workloads.machine(&name.into()))).collect_vec();
        let fronted = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied).filter_map(|instance| Some((instance.address(), instance.placed.machine()?)));
        let fronts = fronted.map(|(instance, on)| {
            let front = reverse_proxy(Some(on.name()), |engine| InstancePlacement { hosting: Hosting::Machine { engine, on: on.clone() }, major: None, r#move: None })?;
            Ok((Link::new(instance, Relation::Configures, front.address()), Demand::pinned(front.address(), on), front))
        });
        for (link, demand, front) in fronts.collect::<Result<Vec<_>, _>>().map_err(|refused| PlanError::Refused(NEVec::new(refused)))? {
            dependencies.links.insert(link);
            if workloads.get(&demand.workload).is_none() {
                workloads.requested.insert(demand.workload.clone(), demand);
            }
            if !instances.contains(&front) {
                instances.push(front);
            }
        }
        none(collisions(&instances, &self.within)).map_err(PlanError::Refused)?;
        let containers = containers.into_iter().filter_map(|container| Some(Container { on: workloads.machine(&(&container.id).into())?, ..container }));
        let daemons = daemons.into_iter().filter_map(|daemon| Some(Daemon { on: workloads.machine(&(&daemon.id).into())?, ..daemon }));
        let resources = Resources { containers: containers.collect(), daemons: daemons.collect(), instances };
        let processes = processes.into_iter().filter_map(|run| {
            let on = workloads.hosts(&(&run.process).into()).filter_map(|(machine, copies)| Some((machine.clone(), copies.try_into().ok()?))).collect();
            Some(Run { on: NEBTreeMap::try_from_map(on)?, ..run })
        });
        let processes = processes.collect();
        routes.retain(|routed| target(routed).is_none_or(|workload| workloads.get(&workload).is_some()));
        dependencies.links.extend(workloads.demands().flat_map(|demand| demand.hosts().map(|(machine, _)| Link::new(&demand.workload, Relation::RunsOn, machine))));
        let (selection, paths) = (dependencies.select(&change, &self.evidence)?, self.paths.clone().selected(&workloads.connections().collect()));
        Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused: BTreeMap::new(), paths, workloads, termination: None })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Placement<Candidates, Candidates> {
    #[must_use]
    pub fn schedule(&self, document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Schedule {
        let mut candidates = self.clone();
        let extending = self.resources.instances.iter().filter_map(|instance| Some((instance, evidence.installed.get(instance.name())?))).flat_map(|(instance, installed)| {
            let changes = move |requested: Installation| requested.preserving(Some(installed)).as_ref() != Ok(installed);
            let extending = instance.shares.iter().filter(move |share| share.installation().is_ok_and(changes));
            extending.map(|share| Link::new(&share.owner, Relation::Configures, instance.address()))
        });
        candidates.dependencies.links.extend(extending);
        let paths = Routes::new(document, environment, &evidence);
        Schedule { candidates, settings: environment.postgres.clone(), within: Subject::from(&environment.id), change, evidence, paths }
    }

    fn demands(&self) -> impl Iterator<Item = Demand> {
        let spread = |workload: Address, on: &Candidates, compute: Compute| {
            let bounds = match on.replicas {
                Replicas::Every => 1..=1,
                Replicas::Count(_) => 0..=on.count(),
            };
            Demand { workload, copies: on.count(), machines: on.machines.iter().map(|machine| (machine.clone(), bounds.clone())).collect(), compute, .. }
        };
        let entered = self.routes.iter().filter_map(|routed| target(routed).filter(|_| self.ingress.is_some())).collect::<BTreeSet<_>>();
        let processes = self.processes.iter().map(move |run| {
            let demand = spread((&run.process).into(), &run.on, Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus, .. });
            Demand { port: run.published.filter(|_| !entered.contains(&demand.workload)), ..demand }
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

    fn prerequisites(&self) -> BTreeSet<Prerequisite> {
        let links = self.dependencies.links();
        let served = links.iter().filter(|link| link.relation == Relation::Needs && matches!(link.from, Address::Resource(_))).map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
        let host = |address| iter::successors(Some(address), |address| served.get(address).copied()).last().unwrap_or(address);
        let runs = grouped::<_, _, Vec<_>>(self.processes.iter().map(|run| (Address::from(&run.process.app), [run])));
        let edges = links.iter().filter(|link| matches!(link.relation, Relation::Needs | Relation::Uses)).flat_map(|link| {
            let target = host(&link.to);
            let run = |run: &&Run<Candidates>| {
                let seeds = matches!((&run.once, &link.to), (Once::Seed { database }, Address::Resource(Owner::App { key, .. })) if database == key);
                Prerequisite { workload: (&run.process).into(), target: target.clone(), private: matches!(target, Address::Instance(_)) && !seeds }
            };
            match &link.from {
                app @ Address::App(_) => runs.get(app).into_iter().flatten().map(run).collect_vec(),
                from => vec![Prerequisite { workload: host(from).clone(), target: target.clone(), private: false }],
            }
        });
        let entries = self.routes.iter().filter_map(|routed| Some(Prerequisite { workload: target(routed)?, target: self.ingress.as_ref()?.into(), private: true }));
        let hosted = self.demands().map(|demand| demand.workload).chain(self.ingress.iter().map(Address::from)).collect::<BTreeSet<_>>();
        edges.chain(entries).filter(|edge| edge.workload != edge.target && hosted.contains(&edge.workload) && hosted.contains(&edge.target)).collect()
    }
}

impl Placement {
    pub fn allocations(&self) -> impl Iterator<Item = Allocation<'_>> {
        self.workloads.demands().flat_map(|demand| demand.hosts().map(|(machine, copies)| Allocation { machine, workload: &demand.workload, copies, compute: demand.compute }))
    }

    pub fn admit(&self, document: &Document, environment: &Environment, evidence: &Evidence) -> (Routes, Result<(), PlanError>) {
        let paths = Routes::new(document, environment, evidence);
        let requested = self.workloads.requested.iter().map(|(workload, demand)| (workload.clone(), demand.clone().observed(evidence)));
        let workloads = Workloads { requested: requested.collect(), ..self.workloads.clone() };
        let admission = Model { workloads: &workloads, evidence, paths: &paths, provisional: false }.admit();
        (paths, admission)
    }
}
