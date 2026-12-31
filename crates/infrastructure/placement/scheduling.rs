use core::{mem::take, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use nonempty_collections::{NEBTreeSet, NEVec};
use zirbana::errors::{Site, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::values::View;
use zirbana_postgres::installation::Installation;

use self::model::{Model, distinct};
use self::occupancy::Fleet;
use self::program::{Domain, Range, whole};
use self::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::{Assignment, Candidates};
use crate::catalog::ServiceEngine;
use crate::dependencies::{Link, Relation};
use crate::errors::{Location, PlacementConflict, PlanError, require_empty};
use crate::inventory::{Availability, Compute, Evidence, Resource, Workload};
use crate::placement::{Intent, Placement};
use crate::selection::{Change, Role};
use crate::services::{DatabaseShare, Hosting, Instance, MessageBinding, ServicePlacement, ShareKind};

// --- [MODULES] -------------------------------------------------------------------------

mod choices;
mod model;
mod occupancy;
mod program;
mod workloads;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchLimits {
    pub time: Option<Duration> = None,
    pub nodes: Option<u64> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    pub machine: Id<{ Kind::Machine }>,
    pub workload: Address,
    pub copies: usize,
    pub compute: Compute,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reserved {
    pub compute: Compute,
    pub unstated: BTreeMap<Resource, BTreeSet<Address>>,
}

#[derive(Debug)]
pub struct Admission {
    pub result: Result<(), NEVec<PlacementConflict>>,
    pub memory: BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, Size>>,
}

// --- [SCHEDULES]

#[derive(Debug)]
pub struct Schedule {
    intent: Intent,
    fleet: Arc<Fleet>,
    change: Change,
    evidence: Evidence,
    joined: BTreeSet<(Address, Address)>,
}

#[derive(Default)]
struct Fitting {
    placed: Option<(Change, Domain)>,
    refused: BTreeMap<Address, NEVec<PlacementConflict>>,
}

impl Schedule {
    // --- [SEARCH]

    pub fn solve(&self, mut limits: SearchLimits) -> Result<Placement, PlanError> {
        let units = self.intent.dependencies.units(&self.change);
        match self.assign(&self.change, None, &mut limits) {
            Err(PlanError::Conflicts(mut conflicts)) if units.len() > 1 => {
                let is_assigned = |unit: &Address| self.evidence.workloads.iter().any(|(workload, known)| known.assigned.is_some() && unit.contains(workload));
                let (assigned, free): (Vec<_>, Vec<_>) = units.into_iter().partition(is_assigned);
                let together = (assigned.len() > 1 && !free.is_empty()).then(|| self.fit(assigned.iter().cloned().collect(), &mut limits));
                let fitting = match together {
                    Some(Ok(placed)) => Fitting { placed: Some(placed), ..Fitting::default() },
                    Some(Err(PlanError::Conflicts(_) | PlanError::Interrupted(_))) | None => self.fit_each(assigned, Fitting::default(), &mut limits)?,
                    Some(Err(error)) => return Err(error),
                };
                let free = free.into_iter().chain(fitting.refused.keys().cloned()).collect();
                match self.fit_each(free, fitting, &mut limits)? {
                    Fitting { placed: Some((change, domain)), refused } => Ok(Placement { refused, ..self.assign(&change, Some(domain), &mut limits)? }),
                    Fitting { placed: None, refused } => {
                        let further = distinct(refused.into_values().flatten().filter(|conflict| !conflicts.contains(conflict)));
                        conflicts.extend(further);
                        Err(PlanError::Conflicts(conflicts))
                    }
                }
            }
            solved => solved,
        }
    }

    fn fit(&self, units: BTreeSet<Address>, limits: &mut SearchLimits) -> Result<(Change, Domain), PlanError> {
        let change = Change { chosen: NEBTreeSet::try_from_set(units), ..self.change };
        let domain = self.propose(&change).and_then(|(_, occupancy)| Model::new(&occupancy).fit(limits))?;
        Ok((change, domain))
    }

    fn fit_each(&self, units: Vec<Address>, fitting: Fitting, limits: &mut SearchLimits) -> Result<Fitting, PlanError> {
        let tried = units.len();
        let fitting = units.into_iter().try_fold(fitting, |Fitting { placed, mut refused }, unit| {
            let chosen = placed.iter().flat_map(|(change, _)| &change.chosen).flatten().chain([&unit]).cloned().collect();
            let earlier = refused.remove(&unit);
            match self.fit(chosen, limits) {
                Ok(together) => Ok::<_, PlanError>(Fitting { placed: Some(together), refused }),
                Err(error) => {
                    refused.insert(unit, conflicts(error, earlier)?);
                    Ok(Fitting { placed, refused })
                }
            }
        })?;
        if fitting.refused.is_empty() || fitting.refused.len() == tried { Ok(fitting) } else { self.fit_each(fitting.refused.keys().cloned().collect(), fitting, limits) }
    }

    fn assign(&self, change: &Change, fitting: Option<Domain>, limits: &mut SearchLimits) -> Result<Placement, PlanError> {
        let (intent, mut occupancy) = self.propose(change)?;
        let (places, choices, unmet, interruption) = {
            let model = Model::new(&occupancy);
            let solution = model.solve(fitting, limits)?;
            (model.assignments(&solution.domain), model.choices(&solution), model.unmet(&solution), solution.interruption)
        };
        occupancy.evidence.assign(places);
        let (relays, joined, mut allocations) = (occupancy.relays(), occupancy.crossed(), occupancy.allocations());
        let intent = intent.assigned(&occupancy, &relays);
        let selection = intent.dependencies.select(change, &self.evidence)?;
        let (reserved, memory) = (occupancy.reserved(&allocations), occupancy.budgets(&intent.resources.instances, &allocations));
        allocations.retain(|held| held.workload.kind() != Kind::Machine);
        Ok(Placement { intent, relays, selection, refused: BTreeMap::new(), unmet, choices, joined, memory, allocations, reserved, interruption, occupancy })
    }

    // --- [PROPOSALS]

    fn propose(&self, change: &Change) -> Result<(Intent, Occupancy), PlanError> {
        let (observed, dependencies, fleet) = (&self.evidence, &self.intent.dependencies, &self.fleet);
        let (selection, present) = (dependencies.select(change, observed)?, dependencies.present(observed));
        let is_kept = |address: &Address| !selection.includes(address);
        let is_new = |address: &Address| !change.removed && selection.includes(address);
        let is_needed = |address: &Address| !change.removed && selection.role(address) == Some(Role::Required);
        let stays = |address: &Address| match selection.role(address) {
            Some(Role::Included) => !change.removed,
            Some(Role::Required) => true,
            Some(Role::Affected) | None => present.contains(address),
        };

        let mut intent = self.intent.retained(stays);
        for instance in &mut intent.resources.instances {
            instance.shares.retain(|share| stays(&share.owner));
            for share in instance.shares.iter_mut().filter(|share| !is_new(&share.owner)) {
                if let ShareKind::Database(DatabaseShare { messages, .. }) = &mut share.kind
                    && let Some(recorded) = &observed.workload(&share.owner).messages
                {
                    let absent = |message: &MessageBinding| !(recorded.contains(&message.native_name) || message.delivery.is_stored() && is_new(&message.name));
                    let omitted = messages.extract_if(.., absent).filter_map(|message| Link::message(&share.owner, &message)).collect::<BTreeSet<_>>();
                    intent.dependencies.links.retain(|link| !omitted.contains(link));
                }
            }
        }

        let entering = intent.places().filter(|(workload, _)| is_new(workload)).filter_map(|(workload, on)| Some((workload, on.clusters().next()?.clone())));
        let staying = observed.workloads.iter().filter(|(workload, _)| is_kept(workload)).filter_map(|(workload, known)| Some((workload.clone(), known.running.as_ref()?.clusters().next()?.clone())));
        let clustered = entering.chain(staying).collect::<BTreeMap<_, _>>();
        let needed = intent.resources.instances.iter().filter(|instance| is_new(&instance.address()) || is_needed(&instance.address()));
        let moving = intent.resources.volumes.iter().map(|volume| Address::from(&volume.id)).filter(is_new).filter_map(|volume| self.stranded(&volume, clustered.get(&volume)));
        let mounts = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.to.kind() == Kind::Volume && stays(&link.from));
        let apart = mounts.filter(|link| is_new(&link.from) || is_new(&link.to)).filter_map(|Link { from, to, .. }| {
            let [on, held] = [from, to].map(|workload| Location::from(clustered.get(workload).cloned()));
            (on != held).then(|| PlacementConflict::Apart { workload: from.clone(), on, volume: to.clone(), held })
        });
        require_empty(needed.flat_map(|instance| self.service_conflicts(instance)).chain(moving).chain(apart)).map_err(PlanError::Conflicts)?;

        let uses = self.intent.uses().filter(|(program, resource)| stays(program) && stays(resource)).collect::<BTreeSet<_>>();
        let callers = uses.iter().filter(|(_, called)| fleet.is_distributed() && called.kind() == Kind::Process).map(|(caller, _)| caller).collect();
        let demands = self.intent.demands(observed, &callers).into_iter().filter(|(workload, _)| is_kept(workload) || !change.removed);
        let (requested, others) = demands.partition::<BTreeMap<_, _>, _>(|(workload, _)| is_new(workload));
        let entrance = || Demand::server(ServiceKind::ReverseProxy, ServiceEngine::Traefik, Compute { .. });
        let fronting = observed.machines.keys().flat_map(|machine| [(proxy(machine), Demand::proxy()), (machine.into(), entrance())]);
        let relays = intent.relays(|workload| clustered.contains_key(workload));
        let is_awaited = |Prerequisite { link, .. }: &Prerequisite| {
            let entrance = ComputeTarget::try_from(&link.to).ok().filter(|_| link.relation == Relation::Serves);
            entrance.is_some_and(|entrance| observed.availability(&entrance) == Availability::Lost)
        };
        let prerequisites = intent.prerequisites(stays, is_new, &relays, fleet).into_iter().filter(|prerequisite| !is_awaited(prerequisite)).collect();
        let required = selection.0.keys().filter(|workload| is_needed(workload)).cloned().collect();
        let workloads = Workloads { requested, others: others.into_iter().chain(fronting).collect(), prerequisites, uses, relays, required };

        let mut evidence = observed.clone();
        for (workload, known) in evidence.workloads.iter_mut().filter(|(workload, _)| !is_kept(workload)) {
            let is_lasting = !change.removed && !clustered.contains_key(workload);
            known.stored.retain(|_| is_lasting);
            *known = take(known).standing(|target| is_lasting && target.try_as_machine_ref().is_some());
        }
        evidence.extend(intent.entrances.iter().map(|machine| (machine.into(), Workload::copy(machine.clone(), Compute { .. }))));
        Ok((intent, Occupancy::new(Arc::clone(fleet), workloads, evidence, self.joined.clone())))
    }

    fn stranded(&self, volume: &Address, cluster: Option<&Id<{ Kind::Cluster }>>) -> Option<PlacementConflict> {
        let known = self.evidence.workload(volume);
        let at = match (known.running.as_ref().and_then(|on| on.clusters().next()), cluster) {
            (Some(held), Some(cluster)) if held == cluster => None,
            (Some(held), _) => Some(Address::from(held)),
            (None, Some(_)) => known.stored.first().map(Address::from),
            (None, None) => None,
        };
        at.map(|at| PlacementConflict::Stored { workload: volume.clone(), at, to: cluster.cloned().into() })
    }

    fn service_conflicts(&self, instance: &Instance<Hosting<Candidates>>) -> Vec<PlacementConflict> {
        let (known, environment) = (self.evidence.workload(&instance.address()), &self.fleet.environment);
        let within = Subject::from(&environment.id);
        let installed = known.server.as_ref().and_then(|server| server.installation.as_ref());
        let settled = |requested: Installation| match installed {
            Some(_) => requested.preserving(installed),
            None => Ok(requested),
        };
        let requested = instance.postgres_installation();
        let set = requested.and_then(|requested| requested.map(|requested| settled(requested).and_then(|installation| installation.parameters(&instance.settings))).transpose());
        let invalid = set.err().into_iter().flat_map(|invalid| invalid.0).map(|invalid| {
            let value = instance.settings.get(&invalid.name);
            let default = environment.postgres.iter().find(|(name, default)| name.eq_ignore_ascii_case(&invalid.name) && value == Some(*default));
            let site = default.map_or_else(|| instance.site(&within), |(name, _)| Site::from(&environment.id).keys(&["postgres", name]));
            PlacementConflict::Invalid(site.refuse(invalid.to_string()))
        });
        let held = instance.hosting.provider().zip(known.stored.first().map(Address::from));
        invalid.chain(held.map(|(offering, at)| PlacementConflict::Stored { workload: instance.address(), at, to: Location::Supplier(Box::new(offering.clone())) })).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    pub fn schedule(&self, view: &View<'_>, change: Change, evidence: Evidence) -> Schedule {
        let mut intent = self.clone();
        let installed = self.resources.instances.iter().filter_map(|instance| Some((instance, evidence.workload(&instance.address()).server.as_ref()?.installation.as_ref()?)));
        intent.dependencies.links.extend(installed.flat_map(|(instance, installed)| {
            let changes = move |requested: Installation| requested.preserving(Some(installed)).as_ref() != Ok(installed);
            let extending = instance.shares.iter().filter(move |share| share.installation().is_ok_and(changes));
            extending.map(|share| Link::new(share.owner.clone(), Relation::Configures, instance.address()))
        }));
        let fleet = Fleet { environment: view.environment.clone(), ports: view.reserved_ports().collect() };
        let joined = evidence.joined(|_| true);
        Schedule { intent, fleet: Arc::new(fleet), change, evidence, joined }
    }
}

impl Placement {
    pub fn admit(&self, on: Option<&Id<{ Kind::Machine }>>, current: &Evidence) -> Admission {
        let mut occupancy = self.occupancy.with(self.occupancy.workloads.clone(), self.evidence(Some(current)));
        let (conflicts, places) = {
            let model = Model::new(&occupancy);
            (model.conflicts(model.program.domain()), model.assignments(model.program.domain()))
        };
        occupancy.evidence.assign(places);
        let is_unread = |host: &Address| host.root().try_as_machine_ref().is_some_and(|machine| !current.machines.contains_key(machine));
        let is_awaited = |here: &Address| self.joined.iter().any(|(source, target)| source == here && is_unread(target) || target == here && is_unread(source));
        let concerns = |machine: &Id<{ Kind::Machine }>, conflict: &PlacementConflict| {
            let runs = |workload: &Address| self.allocations.iter().any(|held| held.machine == *machine && held.workload == *workload);
            let is_early = matches!(conflict, PlacementConflict::Unreachable { .. }) && is_awaited(&machine.into());
            matches!(conflict, PlacementConflict::Count { workload, .. } if runs(workload)) || !is_early && conflict.machine() == Some(machine.name())
        };
        let conflicts = conflicts.into_iter().filter(|conflict| on.is_none_or(|machine| concerns(machine, conflict)));
        Admission { result: require_empty(conflicts), memory: occupancy.budgets(&self.resources.instances, &occupancy.allocations()) }
    }

    pub fn surge(&self, process: &Address, most: usize, current: Option<&Evidence>) -> Result<Option<Assignment>, PlanError> {
        let (workloads, evidence) = (&self.occupancy.workloads, self.evidence(current));
        let known = evidence.workload(process);
        let Some((demand, assigned)) = workloads.get(process).zip(known.assigned.as_ref()) else { return Ok(None) };
        let targets = assigned.0.iter().filter(|(target, copies)| **copies > 0 || target.try_as_cluster_ref().is_some()).map(|(target, &copies)| {
            let is_held = !demand.ports.is_empty() && known.copies(target) > 0;
            (target.clone(), Range::up_to(whole(copies - usize::from(is_held))))
        });
        let demand = Demand { targets: targets.collect(), copies: Range::up_to(whole(most)), scale: None, ports: BTreeSet::new(), ..demand.clone() };
        let successor = process.child(Segment::Release);
        let occupancy = self.occupancy.with(workloads.beside(process, &successor, demand), evidence.settled());
        let model = Model::new(&occupancy);
        match model.solve(None, &mut SearchLimits::default()) {
            Ok(solution) => Ok(model.assignments(&solution.domain).remove(&successor).filter(|assigned| assigned.copies() > 0)),
            Err(PlanError::Conflicts(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn evidence(&self, current: Option<&Evidence>) -> Evidence {
        let planned = self.occupancy.evidence.clone();
        let Some(current) = current else { return planned };
        planned.refreshed(current.clone(), |machine| current.machines.get(machine).is_some_and(|limits| limits.availability.is_usable()))
    }
}

fn conflicts(error: PlanError, earlier: Option<NEVec<PlacementConflict>>) -> Result<NEVec<PlacementConflict>, PlanError> {
    match error {
        PlanError::Conflicts(conflicts) => Ok(conflicts),
        PlanError::Interrupted(reason) => {
            let untried = PlacementConflict::Untried(reason);
            let earlier = earlier.into_iter().flatten().filter(|conflict| *conflict != untried).collect();
            Ok(NEVec::from((untried, earlier)))
        }
        error @ (PlanError::Refused(_) | PlanError::Unbound { .. } | PlanError::Unconnected { .. } | PlanError::Unissued { .. } | PlanError::Solver(_)) => Err(error),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use choices::{Choice, Passed, Unmet};
pub use model::Goal;
pub(crate) use occupancy::Occupancy;
pub use occupancy::proxy;
