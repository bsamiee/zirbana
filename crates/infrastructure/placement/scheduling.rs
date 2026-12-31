use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::filesystem::Server;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::values::SettingValue;
use zirbana_postgres::installation::Installation;
use zirbana_reachability::networks::Attachment;

use self::model::Model;
use self::occupancy::{Fleet, Pool};
use self::program::{Domain, Range, whole};
use self::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::{Assignment, Candidates};
use crate::errors::{PlacementConflict, PlanError, require_empty};
use crate::inventory::{Availability, Compute, Evidence, Resource};
use crate::links::{Link, Relation};
use crate::placement::{Intent, Placement};
use crate::selection::{Change, Role};
use crate::services::{Hosting, Instance, MessageBinding, ServicePlacement, ShareKind};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allocation<'placement> {
    pub machine: &'placement Id<{ Kind::Machine }>,
    pub workload: &'placement Address,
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
    pub result: Result<(), PlanError>,
    pub memory: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>>,
}

// --- [SCHEDULES]

#[derive(Debug)]
pub struct Schedule {
    intent: Intent,
    fleet: Fleet,
    settings: BTreeMap<String, SettingValue>,
    within: Subject,
    change: Change,
    evidence: Evidence,
    joined: BTreeSet<(Address, Address)>,
}

impl Schedule {
    // --- [SEARCH]

    pub fn solve(&self, mut limits: SearchLimits) -> Result<Placement, PlanError> {
        let units = self.intent.dependencies.units(&self.change);
        match self.assign(&self.change, None, &mut limits) {
            Err(PlanError::Conflicts(mut conflicts)) if units.len() > 1 => {
                let is_assigned = |unit: &Address| self.evidence.assigned.keys().any(|workload| unit.contains(workload));
                let (assigned, free): (Vec<_>, Vec<_>) = units.into_iter().partition(is_assigned);
                let together = (assigned.len() > 1 && !free.is_empty()).then(|| self.fit(assigned.iter().cloned().collect(), &mut limits));
                let (fitting, refused) = match together {
                    Some(Ok(fitting)) => (Some(fitting), BTreeMap::new()),
                    Some(Err(PlanError::Conflicts(_) | PlanError::Interrupted(_))) | None => self.fit_each(assigned, None, BTreeMap::new(), &mut limits)?,
                    Some(Err(error)) => return Err(error),
                };
                let (fitting, refused) = self.fit_each(free.into_iter().chain(refused.keys().cloned()).collect(), fitting, refused, &mut limits)?;
                let Some((change, domain)) = fitting else {
                    let further = refused.into_values().flatten().filter(|conflict| !conflicts.contains(conflict)).unique_by(ToString::to_string).collect_vec();
                    conflicts.extend(further);
                    return Err(PlanError::Conflicts(conflicts));
                };
                Ok(Placement { refused, ..self.assign(&change, Some(domain), &mut limits)? })
            }
            solved => solved,
        }
    }

    fn fit(&self, units: BTreeSet<Address>, limits: &mut SearchLimits) -> Result<(Change, Domain), PlanError> {
        let change = Change { chosen: NEBTreeSet::try_from_set(units), ..self.change };
        let domain = self.propose(&change).and_then(|(_, occupancy)| Model::new(&occupancy).fit(limits))?;
        Ok((change, domain))
    }

    fn fit_each(
        &self,
        units: Vec<Address>,
        fitting: Option<(Change, Domain)>,
        refused: BTreeMap<Address, NEVec<PlacementConflict>>,
        limits: &mut SearchLimits,
    ) -> Result<(Option<(Change, Domain)>, BTreeMap<Address, NEVec<PlacementConflict>>), PlanError> {
        let tried = units.len();
        let (fitting, refused) = units.into_iter().try_fold((fitting, refused), |(fitting, mut refused), unit| {
            let chosen = fitting.iter().flat_map(|(change, _): &(Change, Domain)| &change.chosen).flatten().chain([&unit]).cloned().collect();
            let earlier = refused.remove(&unit);
            match self.fit(chosen, limits) {
                Ok(together) => Ok::<_, PlanError>((Some(together), refused)),
                Err(error) => {
                    refused.insert(unit, conflicts(error, earlier)?);
                    Ok((fitting, refused))
                }
            }
        })?;
        if refused.is_empty() || refused.len() == tried { Ok((fitting, refused)) } else { self.fit_each(refused.keys().cloned().collect(), fitting, refused, limits) }
    }

    fn assign(&self, change: &Change, fitting: Option<Domain>, limits: &mut SearchLimits) -> Result<Placement, PlanError> {
        let (intent, mut occupancy) = self.propose(change)?;
        let (assigned, choices, unmet, interruption) = {
            let model = Model::new(&occupancy);
            let solution = model.solve(fitting, limits)?;
            (model.assignments(&solution.domain), model.choices(&solution), model.unmet(&solution), solution.interruption)
        };
        let relays = occupancy.workloads.relays.iter().map(|(database, relaying)| (database.clone(), relaying.iter().flat_map(|workload| occupancy.hosts(&assigned, workload)).cloned().collect()));
        let relays = relays.collect();
        let intent = intent.assigned(&occupancy, &assigned, &relays);
        let (selection, joined, occupied) = (intent.dependencies.select(change, &self.evidence)?, occupancy.joined(&assigned), occupancy.occupied(&assigned));
        let (reserved, memory) = (occupancy.reserved(&assigned, &occupied), occupancy.budgets(&intent.resources.instances, &occupied));
        occupancy.evidence.assigned = assigned;
        Ok(Placement { intent, relays, selection, refused: BTreeMap::new(), unmet, choices, joined, memory, reserved, interruption, occupancy, occupied })
    }

    // --- [PROPOSALS]

    fn propose(&self, change: &Change) -> Result<(Intent, Occupancy), PlanError> {
        let (observed, dependencies) = (&self.evidence, &self.intent.dependencies);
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
                if let ShareKind::Database { messages, .. } = &mut share.kind
                    && let Some(recorded) = observed.messages.get(&share.owner)
                {
                    let absent = |message: &MessageBinding| !(recorded.contains(&message.native_name) || message.delivery.is_stored() && is_new(&message.name));
                    let omitted = messages.extract_if(.., absent).filter_map(|message| Link::message(&share.owner, &message)).collect::<BTreeSet<_>>();
                    intent.dependencies.links.retain(|link| !omitted.contains(link));
                }
            }
        }

        let entering = intent.places().filter(|(workload, _)| is_new(workload)).filter_map(|(workload, on)| Some((workload, on.places().clusters().next()?.clone())));
        let staying = observed.running.iter().filter(|(workload, _)| is_kept(workload)).filter_map(|(workload, on)| Some((workload.clone(), on.clusters().next()?.clone())));
        let clustered = entering.chain(staying).collect::<BTreeMap<_, _>>();
        let needed = intent.resources.instances.iter().filter(|instance| is_new(&instance.address()) || is_needed(&instance.address()));
        let moving = intent.resources.volumes.iter().map(|volume| Address::from(&volume.id)).filter(is_new).filter_map(|volume| self.stranded(&volume, clustered.get(&volume)));
        let mounts = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.to.kind() == Kind::Volume && stays(&link.from));
        let apart = mounts.filter(|link| is_new(&link.from) || is_new(&link.to)).filter_map(|Link { from, to, .. }| {
            let [cluster, held] = [from, to].map(|workload| clustered.get(workload).cloned());
            (cluster != held).then(|| PlacementConflict::Apart { workload: from.clone(), cluster, volume: to.clone(), held })
        });
        require_empty(needed.flat_map(|instance| self.service_conflicts(instance)).chain(moving).chain(apart)).map_err(PlanError::Conflicts)?;

        let calls = dependencies.calls().filter(|(called, caller)| stays(called) && stays(caller)).map(|(called, caller)| (called.clone(), caller.clone())).collect::<BTreeSet<_>>();
        let callers = calls.iter().filter(|_| self.fleet.is_distributed).map(|(_, caller)| caller).collect();
        let demands = self.intent.demands(observed, &callers, stays).into_iter().filter(|(workload, _)| is_kept(workload) || !change.removed);
        let (requested, others) = demands.partition::<BTreeMap<_, _>, _>(|(workload, _)| is_new(workload));
        let required = others.keys().chain(observed.running.keys()).chain(observed.retained.keys()).filter(|workload| is_needed(workload)).cloned().collect();
        let relays = intent.relays(|workload| clustered.contains_key(workload));
        let is_awaited = |Prerequisite { link, .. }: &Prerequisite| {
            let entrance = ComputeTarget::try_from(&link.to).ok().filter(|_| link.relation == Relation::Serves);
            entrance.is_some_and(|entrance| observed.availability(&entrance) == Availability::Lost)
        };
        let prerequisites = intent.prerequisites(stays, is_new, &relays, &self.fleet.filesystems).into_iter().filter(|prerequisite| !is_awaited(prerequisite)).collect();
        let workloads = Workloads { requested, others, prerequisites, calls, clients: intent.clients(), relays, required };

        let is_lasting = |workload: &Address| is_kept(workload) || !change.removed && !clustered.contains_key(workload);
        let running = observed.running.iter().filter(|(workload, _)| is_lasting(workload)).map(|(workload, on)| {
            let stands = |target: &ComputeTarget| is_kept(workload) || target.try_as_machine_ref().is_some();
            (workload.clone(), on.0.iter().filter(|(target, _)| stands(target)).map(|(target, &copies)| (target.clone(), copies)).collect())
        });
        let evidence = Evidence {
            running: running.collect(),
            retained: observed.retained.iter().filter(|(workload, _)| is_lasting(workload)).map(|(workload, stored)| (workload.clone(), stored.clone())).collect(),
            ..observed.clone()
        };
        Ok((intent, Occupancy::new(self.fleet.clone(), workloads, evidence, self.joined.clone())))
    }

    fn stranded(&self, volume: &Address, cluster: Option<&Id<{ Kind::Cluster }>>) -> Option<PlacementConflict> {
        let held = self.evidence.running.get(volume).and_then(|on| on.clusters().next());
        let to = cluster.map_or_else(|| "a machine".to_owned(), ToString::to_string);
        let at = match (held, cluster) {
            (Some(held), Some(cluster)) if held == cluster => None,
            (Some(held), _) => Some(Address::from(held)),
            (None, Some(_)) => self.machine_of(volume),
            (None, None) => None,
        };
        at.map(|at| PlacementConflict::Stored { workload: volume.clone(), at, to })
    }

    fn machine_of(&self, workload: &Address) -> Option<Address> { self.evidence.retained.get(workload)?.first().map(|machine| Segment::Machine(machine.clone()).into()) }

    fn service_conflicts(&self, instance: &Instance<Hosting<Candidates>>) -> Vec<PlacementConflict> {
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
        let held = instance.hosting.provider().zip(self.machine_of(&instance.address()));
        invalid.chain(held.map(|(offering, at)| PlacementConflict::Stored { workload: instance.address(), at, to: offering.to_string() })).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    pub fn schedule(&self, environment: &Environment, change: Change, evidence: Evidence) -> Schedule {
        let mut intent = self.clone();
        let extending = self.resources.instances.iter().filter_map(|instance| Some((instance, evidence.installed.get(instance.name())?))).flat_map(|(instance, installed)| {
            let changes = move |requested: Installation| requested.preserving(Some(installed)).as_ref() != Ok(installed);
            let extending = instance.shares.iter().filter(move |share| share.installation().is_ok_and(changes));
            extending.map(|share| Link::new(share.owner.clone(), Relation::Configures, instance.address()))
        });
        intent.dependencies.links.extend(extending);
        let pools = environment.machine_pools.iter().map(|pool| Pool {
            id: pool.id.clone(),
            members: environment.pool_members(&pool.id).map(|machine| machine.id.clone().into()).collect(),
            least: pool.min.into(),
            spend: pool.spend,
        });
        let filesystems = environment.shared_filesystems.iter().filter_map(|filesystem| {
            let address = Address::from(&filesystem.id);
            match environment.filesystem_server(&filesystem.id)? {
                Server::Machine(machine) => Some((address, machine.into())),
                Server::Supplier(_) => Some((address.clone(), address)),
                Server::External(_) => None,
            }
        });
        let fleet = Fleet {
            entrances: self.entrances.clone(),
            ports: environment.reserved_ports(&self.routes).collect(),
            pools: pools.collect(),
            clusters: environment.clusters.iter().map(|cluster| (cluster.id.clone(), cluster.members().cloned().collect())).collect(),
            filesystems: filesystems.collect(),
            is_distributed: environment.machines.len() + environment.clusters.len() > 1,
        };
        let joined = evidence.joined(|_| true);
        Schedule { intent, fleet, settings: environment.postgres.clone(), within: Subject::from(&environment.id), change, evidence, joined }
    }
}

impl Reserved {
    fn new(parts: &[(&Address, Compute, usize)]) -> Self {
        let unstated = [Resource::Cpu, Resource::Memory].into_iter().flat_map(|resource| {
            let unstated = parts.iter().filter(move |(_, compute, _)| compute.amount(resource) == 0);
            unstated.map(move |&(workload, ..)| (resource, [workload.clone()]))
        });
        Self { compute: Compute::total(&parts.iter().map(|&(_, compute, copies)| (compute, copies))), unstated: grouped(unstated) }
    }
}

impl Placement {
    pub fn allocations(&self) -> impl Iterator<Item = Allocation<'_>> {
        let held = self.occupied.iter().flat_map(|(machine, held)| held.iter().map(move |(workload, &(copies, compute))| Allocation { machine, workload, copies, compute }));
        held.filter(|allocation| allocation.workload.kind() != Kind::Machine)
    }

    pub fn admit(&self, evidence: &Evidence) -> Admission {
        let Occupancy { fleet, workloads, evidence: planned, .. } = &self.occupancy;
        let evidence = planned.refreshed(evidence);
        let joined = evidence.joined(is_addressed);
        let occupancy = Occupancy::new(fleet.clone(), workloads.clone(), evidence, joined);
        let model = Model::new(&occupancy);
        let domain = model.program.domain();
        Admission { result: model.admit(domain), memory: occupancy.budgets(&self.resources.instances, &occupancy.occupied(&model.assignments(domain))) }
    }

    pub fn surge(&self, process: &Address, most: usize, evidence: &Evidence) -> Result<Option<Assignment>, PlanError> {
        let Occupancy { fleet, workloads, evidence: planned, .. } = &self.occupancy;
        let evidence = planned.refreshed(evidence);
        let Some((demand, assigned)) = workloads.get(process).zip(evidence.assigned.get(process)) else { return Ok(None) };
        let targets = assigned.0.iter().filter(|(target, copies)| **copies > 0 || target.try_as_cluster_ref().is_some()).map(|(target, &copies)| {
            let is_held = !demand.ports.is_empty() && evidence.copies(process, target) > 0;
            (target.clone(), Range::up_to(whole(copies - usize::from(is_held))))
        });
        let demand = Demand { targets: targets.collect(), copies: Range::up_to(whole(most)), scale: None, ports: BTreeSet::new(), ..demand.clone() };
        let successor = process.child(Segment::Release);
        let (workloads, evidence) = (workloads.beside(process, &successor, demand), evidence.settled());
        let joined = evidence.joined(is_addressed);
        let occupancy = Occupancy::new(fleet.clone(), workloads, evidence, joined);
        let model = Model::new(&occupancy);
        match model.solve(None, &mut SearchLimits::default()) {
            Ok(solution) => Ok(model.assignments(&solution.domain).remove(&successor).filter(|assigned| assigned.copies() > 0)),
            Err(PlanError::Conflicts(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

const fn is_addressed(attachment: &Attachment) -> bool { attachment.address.is_some() }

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
