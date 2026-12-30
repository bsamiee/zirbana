use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, HostDuty};
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::filesystem::Server;
use zirbana::hosting::ServiceKind;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::values::SettingValue;
use zirbana::volume::{Access, Volume};
use zirbana_postgres::installation::Installation;
use zirbana_reachability::networks::{Attachment, Links};

use self::model::{Model, Solution};
use self::occupancy::{Fleet, Holding, Occupancy, Pool};
use self::program::{Range, whole};
use self::workloads::{Demand, Prerequisite, Workloads};
use crate::candidates::{Assignment, Candidates};
use crate::catalog::{ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::errors::{PlacementConflict, PlanError, require_empty};
use crate::inventory::{Availability, Compute, Evidence, Resource};
use crate::links::{Link, Relation};
use crate::placement::{Intent, Placement};
use crate::resources::{Resources, Run};
use crate::selection::{Change, Role};
use crate::services::{Hosting, Instance, MessageBinding, ServicePlacement, ShareKind, collisions, reverse_proxy};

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
    pub links: Links<Address>,
    pub result: Result<(), PlanError>,
    pub memory: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>>,
}

// --- [ARRANGEMENTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Arrangement {
    fleet: Fleet,
    workloads: Workloads,
    evidence: Evidence,
}

impl Arrangement {
    fn occupancy(&self, links: Links<Address>) -> Occupancy<'_> { Occupancy::new(&self.fleet, &self.workloads, &self.evidence, links) }
}

#[derive(Debug)]
struct Proposal {
    change: Change,
    omitted: BTreeSet<Link>,
    volumes: BTreeSet<Address>,
    arrangement: Arrangement,
}

#[derive(Debug)]
struct Solved {
    proposal: Proposal,
    solution: Solution,
    assigned: BTreeMap<Address, Assignment>,
    instances: Vec<Instance<Hosting>>,
}

impl Solved {
    fn machines(&self, workload: &Address) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
        let evidence = &self.proposal.arrangement.evidence;
        self.assigned.get(workload).into_iter().flat_map(move |assigned| evidence.served(assigned))
    }

    fn places(&self, workload: &Address) -> BTreeSet<ComputeTarget> {
        let cluster = self.proposal.arrangement.workloads.clustered.get(workload).cloned().map(ComputeTarget::from);
        self.machines(workload).cloned().map(ComputeTarget::from).chain(cluster).collect()
    }

    fn mounts(&self, occupancy: &Occupancy<'_>, volume: &Volume<Candidates>, client: &Address) -> BTreeSet<ComputeTarget> {
        let Arrangement { fleet, workloads, evidence } = &self.proposal.arrangement;
        let server = volume.shared_filesystem().and_then(|filesystem| fleet.filesystems.get(&Address::from(filesystem)));
        let is_answering = server.and_then(|server| Id::<{ Kind::Machine }>::try_from(server).ok()).is_none_or(|machine| evidence.availability(&machine).is_usable());
        let path = workloads.prerequisites.iter().find(|prerequisite| is_answering && prerequisite.link.from == *client && Some(&prerequisite.link.to) == server);
        let stands = |machine: &Id<{ Kind::Machine }>| self.assigned.get(client).is_some_and(|assigned| assigned.on(machine).is_some());
        let reaches = |machine: &Id<{ Kind::Machine }>| path.is_none_or(|path| occupancy.joins(path, &machine.into(), &path.link.to));
        self.places(client).into_iter().filter(|target| target.try_as_machine_ref().is_none_or(|machine| stands(machine) || reaches(machine))).collect()
    }

    fn resources(
        &self,
        occupancy: &Occupancy<'_>,
        Resources { containers, daemons, volumes, .. }: &Resources<Candidates, Hosting<Candidates>>,
        dependencies: &Dependencies,
    ) -> Resources<Id<{ Kind::Machine }>, Hosting, BTreeSet<ComputeTarget>> {
        let on = |workload: Address| self.machines(&workload).next().cloned();
        let volumes = volumes.iter().filter_map(|volume| {
            let id = Address::from(&volume.id);
            let is_shared = volume.access != Access::SingleMachine && !self.proposal.arrangement.workloads.clustered.contains_key(&id);
            let clients = dependencies.links().iter().filter(|link| link.to == id).map(|link| &link.from);
            let on = if is_shared { clients.flat_map(|client| self.mounts(occupancy, volume, client)).collect() } else { self.places(&id) };
            (!on.is_empty() || is_shared && self.proposal.volumes.contains(&id)).then(|| Volume { on, ..volume.clone() })
        });
        Resources {
            containers: containers.iter().filter_map(|container| Some(Container { on: on((&container.id).into())?, ..container.clone() })).collect(),
            daemons: daemons.iter().filter_map(|daemon| Some(Daemon { on: on((&daemon.id).into())?, ..daemon.clone() })).collect(),
            instances: self.instances.clone(),
            volumes: volumes.collect(),
        }
    }

    fn links(&self, relays: &BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>, called: &BTreeMap<Address, BTreeSet<ComputeTarget>>) -> Vec<Link> {
        let Arrangement { fleet, workloads, .. } = &self.proposal.arrangement;
        let proxies = self.instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let proxies = proxies.flat_map(|proxy| proxy.hosting.machines().map(move |on| (proxy.address(), on))).collect_vec();
        let storing = self.instances.iter().filter(|instance| interface(instance.category).is_proxied).cartesian_product(&proxies);
        let storing = storing.filter(|(instance, (_, on))| instance.hosting.runs_on(on.name())).map(|(instance, (proxy, _))| Link::new(instance.address(), Relation::Configures, proxy.clone()));
        let calling = called.iter().filter(|_| fleet.is_distributed).cartesian_product(&proxies);
        let calling = calling.filter(|((_, callers), (_, on))| callers.contains(&ComputeTarget::from((*on).clone())));
        let calling = calling.map(|((process, _), (proxy, _))| Link::new(process.clone(), Relation::Configures, proxy.clone()));
        let relayed =
            relays.iter().flat_map(|(database, machines)| machines.iter().map(move |on| Link::new(database.clone(), Relation::Configures, Address::from(on).child(HostDuty::OutboxRelay.into()))));
        let on_machines = self.assigned.iter().filter(|(workload, _)| workload.kind() != Kind::Machine);
        let on_machines = on_machines.flat_map(|(workload, assigned)| assigned.machines().map(move |(on, _)| Link::new(workload.clone(), Relation::RunsOn, on)));
        let in_clusters = workloads.clustered.iter().map(|(workload, cluster)| Link::new(workload.clone(), Relation::RunsOn, cluster));
        let fronting = proxies.iter().map(|(proxy, on)| Link::new(proxy.clone(), Relation::RunsOn, *on));
        storing.chain(calling).chain(relayed).chain(on_machines).chain(in_clusters).chain(fronting).collect()
    }

    fn joined(&self, occupancy: &Occupancy<'_>, links: Links<Address>) -> Links<Address> {
        let stands = |workload: &Address| match workload.kind() {
            Kind::SharedFilesystem => vec![workload.clone()],
            _ if self.assigned.get(workload).is_some_and(|assigned| matches!(assigned, Assignment::Machines(_))) => self.machines(workload).map(Address::from).collect(),
            _ => occupancy.place(workload).unwrap_or_default().iter().map(Address::from).collect(),
        };
        let joined = self.proposal.arrangement.workloads.prerequisites.iter().filter(|prerequisite| !prerequisite.is_local()).flat_map(|prerequisite| {
            let Link { from, to, .. } = &prerequisite.link;
            let (dialing, answering) = if prerequisite.is_entry() { (to, from) } else { (from, to) };
            stands(dialing).into_iter().cartesian_product(stands(answering)).collect_vec()
        });
        let joined = joined.collect::<BTreeSet<_>>();
        links.only(&joined.iter().map(|(dialing, answering)| (dialing, answering)).collect())
    }

    fn occupied(&self, occupancy: &Occupancy<'_>) -> BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>> {
        let proxies = self.instances.iter().filter(|instance| instance.category == ServiceKind::ReverseProxy);
        let front = Compute { memory: ServiceEngine::Traefik.memory(ServiceKind::ReverseProxy), .. };
        let fronts = proxies.flat_map(|proxy| proxy.hosting.machines().map(move |on| (on.clone(), [(proxy.address(), (1, front))])));
        let machines = self.assigned.values().flat_map(Assignment::hosts).collect::<BTreeSet<_>>();
        let placed = machines.into_iter().flat_map(|machine| {
            let requested = occupancy.requested(machine).filter_map(|holding| Some(Holding { copies: self.assigned.get(holding.workload)?.on(machine)?.get(), ..holding }));
            let held = requested.chain(occupancy.holdings(machine)).map(|holding| (machine.clone(), [(holding.workload.clone(), (holding.copies, holding.compute))]));
            held.collect_vec()
        });
        grouped(placed.chain(fronts))
    }

    fn reserved(&self, occupied: &BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>>) -> BTreeMap<Id<{ Kind::Machine }>, Reserved> {
        let Arrangement { workloads, evidence, .. } = &self.proposal.arrangement;
        let ranges = iter::chain(&workloads.requested, &workloads.others).filter(|(workload, _)| self.assigned.contains_key(*workload) && !workloads.clustered.contains_key(*workload));
        let ranges = ranges.filter_map(|(workload, demand)| Some((workload, demand, demand.scale?.share))).collect_vec();
        let shares = ranges.iter().flat_map(|&(workload, demand, share)| {
            let observed = evidence.compute.get(workload);
            let largest = observed.and_then(|held| held.values().copied().reduce(Compute::reserve));
            let compute = move |machine: &Id<{ Kind::Machine }>| demand.running(observed.and_then(|held| held.get(machine.name())).copied().or(largest));
            demand.machines.keys().map(move |machine| (machine.clone(), [(workload, compute(machine), share)]))
        });
        let fixed = occupied.iter().flat_map(|(machine, held)| held.iter().map(move |(workload, &(copies, compute))| (machine, workload, copies, compute)));
        let fixed = fixed.filter(|(_, workload, ..)| !ranges.iter().any(|(range, ..)| range == workload)).map(|(machine, workload, copies, compute)| {
            let least = workloads.get(workload).and_then(Demand::elastic).or(compute.memory);
            (machine.clone(), [(workload, Compute { memory: least, ..compute }, copies)])
        });
        let parts = grouped::<_, _, Vec<_>>(shares.chain(fixed));
        parts.into_iter().map(|(machine, parts)| (machine, Reserved::new(&parts))).collect()
    }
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
    links: Links<Address>,
}

impl Schedule {
    // --- [SEARCH]

    pub fn solve(&self, mut limits: SearchLimits) -> Result<Placement, PlanError> {
        let units = self.intent.dependencies.units(&self.change);
        match self.assign(self.change.clone(), true, &mut limits) {
            Ok(solved) => self.placement(&solved, BTreeMap::new()),
            Err(PlanError::Conflicts(mut conflicts)) if units.len() > 1 => {
                let is_assigned = |unit: &Address| self.evidence.assigned.keys().any(|workload| unit.contains(workload));
                let (assigned, free): (Vec<_>, Vec<_>) = units.into_iter().partition(is_assigned);
                let (fitting, refused) = self.assign_each(assigned, None, BTreeMap::new(), &mut limits)?;
                match self.assign_each(free.into_iter().chain(refused.keys().cloned()).collect(), fitting, refused, &mut limits)? {
                    (Some(fitting), refused) => match self.assign(fitting.proposal.change.clone(), true, &mut limits) {
                        Err(PlanError::Interrupted(reason)) => self.placement(&Solved { solution: Solution { interruption: Some(reason), ..fitting.solution }, ..fitting }, refused),
                        best => self.placement(&best?, refused),
                    },
                    (None, refused) => {
                        let further = refused.into_values().flatten().filter(|conflict| !conflicts.contains(conflict)).unique_by(ToString::to_string).collect_vec();
                        conflicts.extend(further);
                        Err(PlanError::Conflicts(conflicts))
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    fn assign_each(
        &self,
        units: Vec<Address>,
        fitting: Option<Solved>,
        refused: BTreeMap<Address, NEVec<PlacementConflict>>,
        limits: &mut SearchLimits,
    ) -> Result<(Option<Solved>, BTreeMap<Address, NEVec<PlacementConflict>>), PlanError> {
        let tried = units.len();
        let (fitting, refused) = units.into_iter().try_fold((fitting, refused), |(fitting, mut refused), unit| {
            let chosen = fitting.iter().flat_map(|solved: &Solved| &solved.proposal.change.chosen).flatten().chain([&unit]).cloned().collect();
            let earlier = refused.remove(&unit);
            match self.assign(Change { chosen: NEBTreeSet::try_from_set(chosen), ..self.change }, false, limits) {
                Ok(together) => Ok::<_, PlanError>((Some(together), refused)),
                Err(error) => {
                    refused.insert(unit, conflicts(error, earlier)?);
                    Ok((fitting, refused))
                }
            }
        })?;
        if refused.is_empty() || refused.len() == tried { Ok((fitting, refused)) } else { self.assign_each(refused.keys().cloned().collect(), fitting, refused, limits) }
    }

    fn assign(&self, change: Change, is_optimal: bool, limits: &mut SearchLimits) -> Result<Solved, PlanError> {
        let (proposal, candidates) = self.propose(change)?;
        let Arrangement { fleet, workloads, evidence } = &proposal.arrangement;
        let (solution, assigned) = {
            let occupancy = proposal.arrangement.occupancy(self.links.clone());
            let model = Model::new(&occupancy);
            let solution = model.solve(is_optimal, limits)?;
            let assigned = model.assignments(&solution.domain);
            (solution, assigned)
        };
        let hosts = |workload: &Address| assigned.get(workload).into_iter().flat_map(|assigned| evidence.served(assigned)).cloned().collect::<BTreeSet<_>>();
        let mut instances = candidates.into_iter().filter_map(|instance| instance.assigned(hosts)).collect_vec();
        let storing = instances.iter().filter(|instance| interface(instance.category).is_proxied).flat_map(|instance| instance.hosting.machines().cloned());
        let calling = workloads.calls.iter().filter(|_| fleet.is_distributed).flat_map(|(_, caller)| hosts(caller));
        let fronted = storing.chain(calling).collect::<BTreeSet<_>>();
        instances.extend(fronted.into_iter().map(|on| reverse_proxy(Some(on.name()), |engine| Hosting::Machines { engine, on: NEBTreeSet::new(on.clone()) })));
        require_empty(collisions(&instances, &self.within)).map_err(PlanError::Refused)?;
        Ok(Solved { proposal, solution, assigned, instances })
    }

    // --- [PROPOSALS]

    fn propose(&self, change: Change) -> Result<(Proposal, Vec<Instance<Hosting<Candidates>>>), PlanError> {
        let (intent, observed) = (&self.intent, &self.evidence);
        let (selection, present) = (intent.dependencies.select(&change, observed)?, intent.dependencies.present(observed));
        let is_new = |address: &Address| !change.removed && selection.role(address) == Some(Role::Included);
        let is_needed = |address: &Address| !change.removed && selection.role(address) == Some(Role::Required);
        let is_kept = |address: &Address| selection.role(address) != Some(Role::Included);
        let stays = |address: &Address| match selection.role(address) {
            Some(Role::Included) => !change.removed,
            Some(Role::Required) => true,
            Some(Role::Affected) | None => present.contains(address),
        };
        let volumes = || intent.resources.volumes.iter().map(|volume| Address::from(&volume.id));

        let mut omitted = BTreeSet::new();
        let instances = intent.resources.instances.iter().filter(|instance| stays(&instance.address())).cloned().map(|mut instance| {
            instance.shares.retain(|share| stays(&share.owner));
            for share in instance.shares.iter_mut().filter(|share| !is_new(&share.owner)) {
                if let ShareKind::Database { messages, .. } = &mut share.kind
                    && let Some(recorded) = observed.messages.get(&share.owner)
                {
                    let absent = |message: &MessageBinding| !(recorded.contains(&message.native_name) || message.delivery.is_stored() && is_new(&message.name));
                    omitted.extend(messages.extract_if(.., absent).filter_map(|message| Link::message(&share.owner, &message)));
                }
            }
            instance
        });
        let instances = instances.collect_vec();

        let kept = observed.clustered.iter().filter(|(workload, _)| is_kept(workload)).map(|(workload, held)| (workload.clone(), held.clone())).collect::<BTreeMap<_, _>>();
        let entering = intent.clustered().into_iter().filter(|(workload, _)| is_new(workload));
        let clustered = entering.chain(kept.iter().map(|(workload, (cluster, _))| (workload.clone(), cluster.clone()))).collect::<BTreeMap<_, _>>();
        let needed = instances.iter().filter(|instance| is_new(&instance.address()) || is_needed(&instance.address()));
        let moving = volumes().filter(is_new).filter_map(|volume| self.stranded(&volume, clustered.get(&volume)));
        let mounts = intent.dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.to.kind() == Kind::Volume && stays(&link.from));
        let apart = mounts.filter(|link| is_new(&link.from) || is_new(&link.to)).filter_map(|Link { from, to, .. }| {
            let [cluster, held] = [from, to].map(|workload| clustered.get(workload).cloned());
            (cluster != held).then(|| PlacementConflict::Apart { workload: from.clone(), cluster, volume: to.clone(), held })
        });
        require_empty(needed.flat_map(|instance| self.service_conflicts(instance)).chain(moving).chain(apart)).map_err(PlanError::Conflicts)?;

        let demands = intent.demands(observed, stays).into_iter().filter(|(workload, _)| is_kept(workload) || !change.removed);
        let (requested, others) = demands.partition::<BTreeMap<_, _>, _>(|(workload, _)| is_new(workload));
        let required = others.keys().chain(observed.running.keys()).chain(observed.retained.keys()).filter(|workload| is_needed(workload)).cloned().collect();
        let calls = intent.dependencies.calls().filter(|(called, caller)| stays(called) && stays(caller)).map(|(called, caller)| (called.clone(), caller.clone())).collect();
        let relays = intent.relays(&instances, &clustered);
        let is_awaited = |Prerequisite { link, .. }: &Prerequisite| {
            let entrance = Id::<{ Kind::Machine }>::try_from(&link.to).ok().filter(|_| link.relation == Relation::Serves);
            entrance.is_some_and(|entrance| observed.availability(&entrance) == Availability::Lost)
        };
        let prerequisites = intent.prerequisites(stays, is_new, &omitted, &relays, &self.fleet.filesystems);
        let prerequisites = prerequisites.into_iter().filter(|prerequisite| !is_awaited(prerequisite)).collect();
        let is_on_machines = |workload: &Address| is_kept(workload) || !change.removed && !clustered.contains_key(workload);
        let evidence = Evidence {
            running: observed.running.iter().filter(|(workload, _)| is_on_machines(workload)).map(|(workload, hosts)| (workload.clone(), hosts.clone())).collect(),
            clustered: kept,
            retained: observed.retained.iter().filter(|(workload, _)| is_on_machines(workload)).map(|(workload, stored)| (workload.clone(), stored.clone())).collect(),
            ..observed.clone()
        };
        let volumes = volumes().filter(stays).collect();
        let workloads = Workloads { requested, others, clustered, prerequisites, calls, clients: intent.clients(), relays, required };
        Ok((Proposal { change, omitted, volumes, arrangement: Arrangement { fleet: self.fleet.clone(), workloads, evidence } }, instances))
    }

    fn stranded(&self, volume: &Address, cluster: Option<&Id<{ Kind::Cluster }>>) -> Option<PlacementConflict> {
        let held = self.evidence.clustered.get(volume).map(|(held, _)| held);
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

    // --- [PLACEMENTS]

    fn placement(&self, solved: &Solved, refused: BTreeMap<Address, NEVec<PlacementConflict>>) -> Result<Placement, PlanError> {
        let Solved { proposal: Proposal { change, omitted, arrangement, .. }, solution, assigned, instances } = solved;
        let occupancy = arrangement.occupancy(self.links.clone());
        let model = Model::new(&occupancy);
        let (choices, unmet) = (model.choices(solution), model.unmet(solution));

        let mut dependencies = self.intent.dependencies.clone();
        dependencies.links.retain(|link| !omitted.contains(link));
        let processes = self.intent.processes.iter().filter_map(|run| Some(Run { on: assigned.get(&Address::from(&run.process))?.clone(), ..run.clone() })).collect_vec();
        let resources = solved.resources(&occupancy, &self.intent.resources, &dependencies);
        let running = processes.iter().map(|run| Address::from(&run.process)).chain(resources.containers.iter().map(|container| Address::from(&container.id))).collect::<BTreeSet<_>>();
        let routes = self.intent.routes.iter().filter(|routed| routed.route.target.declared().is_none_or(|workload| running.contains(workload))).cloned().collect();
        let called = dependencies.calls().map(|(process, caller)| (process.clone(), solved.places(caller))).filter(|(_, places)| !places.is_empty());
        let called = grouped::<_, _, BTreeSet<_>>(called);
        let relays =
            arrangement.workloads.relays.iter().map(|(database, relaying)| (database.clone(), relaying.iter().flat_map(|workload| solved.machines(workload)).cloned().collect::<BTreeSet<_>>()));
        let relays = relays.collect::<BTreeMap<_, _>>();
        dependencies.links.extend(solved.links(&relays, &called));

        let occupied = solved.occupied(&occupancy);
        let (reserved, memory) = (solved.reserved(&occupied), occupancy.budgets(instances, assigned));
        let (selection, links) = (dependencies.select(change, &self.evidence)?, solved.joined(&occupancy, self.links.clone()));
        let (entrances, interruption) = (self.intent.entrances.clone(), solution.interruption);
        let arrangement = Arrangement { evidence: Evidence { assigned: assigned.clone(), ..arrangement.evidence.clone() }, ..arrangement.clone() };
        Ok(Placement { resources, processes, routes, entrances, called, relays, dependencies, selection, refused, unmet, choices, links, memory, reserved, interruption, arrangement, occupied })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    #[must_use]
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
            members: environment.machines.iter().filter(|machine| machine.pool.as_ref() == Some(&pool.id)).map(|machine| machine.id.clone()).collect(),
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
        let links = evidence.links(|_| true);
        Schedule { intent, fleet, settings: environment.postgres.clone(), within: Subject::from(&environment.id), change, evidence, links }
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

    #[must_use]
    pub fn admit(&self, evidence: &Evidence) -> Admission {
        let Arrangement { fleet, workloads, evidence: planned } = &self.arrangement;
        let evidence = planned.refreshed(evidence);
        let links = evidence.links(is_addressed);
        let occupancy = Occupancy::new(fleet, workloads, &evidence, links.clone());
        let model = Model::new(&occupancy);
        let result = model.admit(model.program.domain());
        Admission { links, result, memory: occupancy.budgets(&self.resources.instances, &evidence.assigned) }
    }

    pub fn surge(&self, process: &Address, most: usize, evidence: &Evidence) -> Result<Option<Assignment>, PlanError> {
        let Arrangement { fleet, workloads, evidence: planned } = &self.arrangement;
        let evidence = planned.refreshed(evidence);
        let Some((demand, assigned)) = workloads.get(process).zip(evidence.assigned.get(process)) else { return Ok(None) };
        let machines = assigned.machines().map(|(machine, copies)| {
            let is_held = !demand.ports.is_empty() && evidence.copies(process, machine) > 0;
            (machine.clone(), Range::up_to(whole(copies.get() - usize::from(is_held))))
        });
        let demand = Demand { machines: machines.collect(), copies: Range::up_to(whole(most)), scale: None, ports: BTreeSet::new(), ..demand.clone() };
        let successor = process.child(Segment::Release);
        let (workloads, evidence) = (workloads.beside(process, &successor, demand), evidence.settled());
        let occupancy = Occupancy::new(fleet, &workloads, &evidence, evidence.links(is_addressed));
        let model = Model::new(&occupancy);
        match model.solve(true, &mut SearchLimits::default()) {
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
        PlanError::Refused(refusals) => Ok(refusals.into_nonempty_iter().map(PlacementConflict::Invalid).collect()),
        PlanError::Interrupted(reason) => {
            let untried = PlacementConflict::Untried(reason);
            let earlier = earlier.into_iter().flatten().filter(|conflict| *conflict != untried).collect();
            Ok(NEVec::from((untried, earlier)))
        }
        error @ (PlanError::Unbound { .. } | PlanError::Unconnected { .. } | PlanError::Unissued { .. } | PlanError::Solver(_)) => Err(error),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use choices::{Choice, Passed, Unmet};
pub use model::Goal;
pub use occupancy::proxy;
