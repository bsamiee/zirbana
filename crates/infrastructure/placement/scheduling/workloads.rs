use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::container::Run;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Kind, Segment};
use zirbana::volume::Access;
use zirbana_service_manager::supervision::Logs;

use super::program::{Range, whole};
use crate::candidates::{Candidates, Copies};
use crate::catalog::{ServiceEngine, interface};
use crate::inventory::{Availability, Compute, Evidence};
use crate::links::{Effect, Link, Relation};
use crate::placement::Intent;
use crate::services::{Hosting, Instance, ServicePlacement, Share};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEMANDS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Demand {
    pub targets: BTreeMap<ComputeTarget, Range> = BTreeMap::new(),
    pub copies: Range = Range::exactly(0),
    pub scale: Option<Scale> = None,
    pub declared: Compute = Compute { .. },
    pub reserved: Compute = Compute { .. },
    pub ports: BTreeSet<NonZero<u16>> = BTreeSet::new(),
    pub requirements: BTreeSet<Address> = BTreeSet::new(),
    pub load: Load = Load::Fixed,
    pub is_proxied: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Scale {
    pub desired: u32,
    pub share: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Load {
    #[default]
    Fixed,
    Proxy,
    Task,
    Elastic(Size),
    Divided(Size),
}

impl Demand {
    fn new(on: &Candidates, desired: Option<usize>, is_left_out: impl Fn(&ComputeTarget) -> bool) -> Self {
        let any = Range::up_to(whole(on.copies.per_target().get()));
        let targets = |range: &dyn Fn(&ComputeTarget) -> Range| on.targets.iter().map(|target| (target.clone(), range(target))).collect::<BTreeMap<_, _>>();
        match on.copies {
            Copies::Each => {
                let targets = targets(&|target| Range::exactly((!is_left_out(target)).into()));
                let copies = Range::exactly(targets.values().map(|range| range.most).sum::<u32>().max(1));
                Self { targets, copies, .. }
            }
            Copies::Count(count) => Self { targets: targets(&|_| any), copies: Range::exactly(whole(count.get())), .. },
            Copies::Apart(count) => {
                let targets = targets(&|target| if is_left_out(target) { Range::exactly(0) } else { any });
                let left_out = targets.values().filter(|range| range.most == 0).count();
                Self { targets, copies: Range::exactly(whole(count.get().saturating_sub(left_out).max(1))), .. }
            }
            Copies::Between { least, most } => {
                let desired = whole(desired.unwrap_or(least).min(most.get()).max(least));
                let share = most.get().div_ceil(on.targets.len().get());
                Self { targets: targets(&|_| Range::up_to(desired)), copies: Range { least: whole(least), most: desired }, scale: Some(Scale { desired, share }), .. }
            }
        }
    }

    pub(super) fn server(category: ServiceKind, engine: ServiceEngine, declared: Compute) -> Self {
        let default = engine.memory(category).filter(|_| declared.memory.is_none());
        let load = match (engine, default.filter(|_| engine.fixed_memory(category).is_none())) {
            (_, None) => Load::Fixed,
            (ServiceEngine::Postgres, Some(least)) => Load::Divided(least),
            (_, Some(least)) => Load::Elastic(least),
        };
        let logs = log_bytes(Logs::default()).saturating_mul(engine.ports().len() as u64);
        let reserved = Compute { memory: declared.memory.or(default), disk_bytes: logs, ..declared };
        Self { declared, reserved, load, is_proxied: interface(category).is_proxied, .. }
    }

    pub(super) fn proxy() -> Self { Self { load: Load::Proxy, ..Self::server(ServiceKind::ReverseProxy, ServiceEngine::Traefik, Compute { .. }) } }

    pub(super) const fn is_asleep(&self) -> bool { matches!(self.scale, Some(Scale { desired: 0, .. })) }

    pub(super) const fn seated(&self) -> Range { if self.is_asleep() { Range::exactly(1) } else { self.copies } }

    pub(super) const fn is_task(&self) -> bool { matches!(self.load, Load::Task) }

    pub(super) const fn elastic(&self) -> Option<Size> {
        match self.load {
            Load::Elastic(least) | Load::Divided(least) => Some(least),
            Load::Fixed | Load::Proxy | Load::Task => None,
        }
    }

    pub(super) fn starting(&self, observed: Option<Compute>) -> Compute {
        let reserved = self.reserved.reserve(observed.unwrap_or_default());
        match self.load {
            Load::Divided(least) => Compute { memory: Some(least), ..reserved },
            Load::Elastic(_) | Load::Fixed | Load::Proxy | Load::Task => reserved,
        }
    }

    pub(super) fn running(&self, observed: Option<Compute>) -> Compute { Compute { disk_bytes: 0, ..self.reserved.reserve(observed.unwrap_or_default()) } }
}

// --- [PREREQUISITES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Prerequisite {
    pub link: Link,
    pub is_new: bool,
}

impl Prerequisite {
    pub(super) fn is_local(&self) -> bool { matches!(self.link.to.kind(), Kind::Volume | Kind::Container) }

    pub(super) fn is_entry(&self) -> bool { self.link.relation == Relation::Serves }
}

// --- [WORKLOADS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Workloads {
    pub requested: BTreeMap<Address, Demand>,
    pub others: BTreeMap<Address, Demand>,
    pub prerequisites: BTreeSet<Prerequisite>,
    pub calls: BTreeSet<(Address, Address)>,
    pub clients: BTreeMap<Address, BTreeSet<Address>>,
    pub relays: BTreeMap<Address, Vec<Address>>,
    pub required: BTreeSet<Address>,
}

impl Workloads {
    pub(super) fn get(&self, workload: &Address) -> Option<&Demand> { self.requested.get(workload).or_else(|| self.others.get(workload)) }

    pub(super) fn beside(&self, process: &Address, successor: &Address, demand: Demand) -> Self {
        let needed = self.prerequisites.iter().filter(|prerequisite| prerequisite.link.from == *process);
        let clients = self.clients.iter().map(|(database, clients)| {
            let successor = clients.contains(process).then(|| successor.clone());
            (database.clone(), clients.iter().cloned().chain(successor).collect())
        });
        Self {
            requested: BTreeMap::from([(successor.clone(), demand)]),
            others: iter::chain(&self.requested, &self.others).map(|(workload, demand)| (workload.clone(), demand.clone())).collect(),
            prerequisites: needed.map(|Prerequisite { link, .. }| Prerequisite { link: Link { from: successor.clone(), ..link.clone() }, is_new: true }).collect(),
            calls: self.calls.iter().filter(|(_, caller)| caller == process).map(|(called, _)| (called.clone(), successor.clone())).collect(),
            clients: clients.collect(),
            relays: BTreeMap::new(),
            required: BTreeSet::new(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Intent {
    pub(super) fn demands(&self, observed: &Evidence, callers: &BTreeSet<&Address>, stays: impl Fn(&Address) -> bool) -> BTreeMap<Address, Demand> {
        let hosted = self.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some());
        let suppliers = hosted.flat_map(|instance| instance.shares.iter().flat_map(Share::sources).map(move |source| (source, instance.address()))).collect::<BTreeMap<_, _>>();
        let uses = self.dependencies.consumers().map(|(program, resource)| (program, iter::chain([resource.clone()], suppliers.get(resource).cloned())));
        let uses = grouped::<_, _, BTreeSet<_>>(uses);
        let program = |address: Address, on: &Candidates, declared: Compute, logs: Option<Logs<Size>>, load: Load| {
            let (requirements, is_proxied) = (uses.get(&address).cloned().unwrap_or_default(), callers.contains(&address));
            let reserved = Compute { disk_bytes: logs.map_or(0, log_bytes), ..declared };
            let assigned = observed.assigned.get(&address);
            let is_left_out = |target: &ComputeTarget| match observed.availability(target) {
                _ if assigned.is_some_and(|assigned| assigned.on(target).is_none()) => true,
                Availability::Lost => true,
                Availability::Cordoned | Availability::Retiring => observed.copies(&address, target) == 0,
                Availability::Absent | Availability::Unordered | Availability::Ordered | Availability::Unreachable | Availability::Active => false,
            };
            let demand = Demand { declared, reserved, requirements, load, is_proxied, ..Demand::new(on, observed.desired(&address), is_left_out) };
            (address, demand)
        };

        let processes = self.processes.iter().map(|run| {
            let load = if run.trigger.is_task() { Load::Task } else { Load::Fixed };
            let declared = Compute { cpus: run.cpus, memory: run.memory, gpus: run.gpus, .. };
            let (process, demand) = program((&run.process).into(), &run.on, declared, Some(Logs::default()), load);
            (process, Demand { ports: run.published.into_iter().filter(|_| run.on.machines().next().is_some()).collect(), ..demand })
        });
        let containers = self.resources.containers.iter().map(|container| {
            let load = if container.run == Run::Manual { Load::Task } else { Load::Fixed };
            program((&container.id).into(), &container.on, Compute { cpus: container.cpus, memory: container.memory, .. }, Some(container.logs), load)
        });
        let daemons = self.resources.daemons.iter().map(|daemon| {
            let declared = Compute { cpus: daemon.limits.cpus.map(Cpus::from), memory: daemon.limits.memory, .. };
            program((&daemon.id).into(), &daemon.on, declared, None, Load::Fixed)
        });
        let servers = self.resources.instances.iter().filter_map(|instance| {
            let Hosting::Machines { engine, on } = &instance.hosting else { return None };
            let server = Demand::server(instance.category, *engine, Compute { cpus: instance.cpus, memory: instance.memory, .. });
            let requirements = instance.shares.iter().flat_map(Share::sources).filter(|source| stays(source)).cloned().collect();
            let stored = observed.retained.get(&instance.address());
            let is_stored = |target: &ComputeTarget| target.try_as_machine_ref().zip(stored).is_some_and(|(machine, stored)| stored.contains(machine.name()));
            let is_left_out = |target: &ComputeTarget| observed.availability(target) == Availability::Lost && is_stored(target);
            let Demand { targets, copies, scale, .. } = Demand::new(on, None, is_left_out);
            Some((instance.address(), Demand { targets, copies, scale, requirements, ..server }))
        });
        let volumes = self.resources.volumes.iter().filter(|volume| volume.access == Access::SingleMachine);
        let volumes = volumes.map(|volume| (Address::from(&volume.id), Demand::new(&volume.on, None, |_| false)));
        processes.chain(containers).chain(daemons).chain(servers).chain(volumes).collect()
    }

    pub(super) fn clients(&self) -> BTreeMap<Address, BTreeSet<Address>> {
        grouped(self.dependencies.consumers().filter(|(_, resource)| resource.kind() == Kind::Database).map(|(program, database)| (database.clone(), [program.clone()])))
    }

    pub(super) fn relays(&self, is_clustered: impl Fn(&Address) -> bool) -> BTreeMap<Address, Vec<Address>> {
        let runs = self.dependencies.runs();
        let shares = self.resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let relaying = shares.filter(|(_, share)| share.kind.messages().next().is_some()).map(|(instance, share)| {
            let relays = match &instance.hosting {
                Hosting::Provider { .. } => share.owner.parent().and_then(|app| runs.get(&app)).into_iter().flatten().copied().cloned().collect(),
                Hosting::Machines { .. } | Hosting::Unserved(_) => vec![instance.address()],
            };
            (share.owner.clone(), relays.into_iter().filter(|workload| !is_clustered(workload)).collect())
        });
        relaying.collect()
    }

    pub(super) fn prerequisites(
        &self,
        stays: impl Fn(&Address) -> bool,
        is_new: impl Fn(&Address) -> bool,
        relays: &BTreeMap<Address, Vec<Address>>,
        filesystems: &BTreeMap<Address, Address>,
    ) -> BTreeSet<Prerequisite> {
        let (links, runs) = (self.dependencies.links(), self.dependencies.runs());
        let homes = links.iter().filter(|link| link.relation == Relation::Needs && link.from.kind() != Kind::App && link.to.kind() != Kind::Volume);
        let homes = homes.map(|link| (&link.from, &link.to)).collect::<BTreeMap<_, _>>();
        let home = |address| iter::successors(Some(address), |address| homes.get(address).copied()).last().unwrap_or(address);
        let shared = self.resources.volumes.iter().filter(|volume| volume.access != Access::SingleMachine);
        let shared = shared.map(|volume| (Address::from(&volume.id), volume.shared_filesystem().map(Address::from)));
        let mounted = links.iter().map(|link| &link.to).filter(|address| address.kind() == Kind::SharedFilesystem).map(|filesystem| (filesystem.clone(), Some(filesystem.clone())));
        let mounted = shared.chain(mounted).collect::<BTreeMap<_, _>>();
        let server = |address| match mounted.get(home(address)) {
            Some(filesystem) => filesystems.get(filesystem.as_ref()?),
            None => Some(home(address)),
        };

        let connected = links.iter().filter(|link| link.relation.has(Effect::Connects) && link.to.kind() != Kind::Machine && stays(&link.from));
        let connected = connected.filter_map(|link| Some((link, server(&link.to)?))).flat_map(|(link, to)| {
            let relaying = || relays.get(&link.from).map(|relays| relays.iter().collect());
            let consumers = runs.get(&link.from).cloned().or_else(relaying).unwrap_or_else(|| vec![home(&link.from)]);
            consumers.into_iter().map(|from| Prerequisite { link: Link::new(from.clone(), link.relation, to.clone()), is_new: is_new(&link.from) }).collect_vec()
        });
        let entered = self.routes.iter().filter_map(|routed| Some((routed, routed.route.target.declared()?))).cartesian_product(&self.entrances).map(|((routed, workload), entrance)| {
            let route = Address::from(Segment::Route(routed.hostname.clone()));
            Prerequisite { link: Link::new(workload.clone(), Relation::Serves, entrance), is_new: is_new(&route) }
        });
        let elsewhere = self.resources.instances.iter().filter(|instance| !matches!(instance.hosting, Hosting::Machines { .. })).map(Instance::address).collect::<BTreeSet<_>>();
        connected.chain(entered).filter(|Prerequisite { link, .. }| link.from != link.to && !elsewhere.contains(&link.to)).collect()
    }
}

fn log_bytes(Logs { max_size: Size(size), max_files }: Logs<Size>) -> u64 { size.get().saturating_mul(max_files.get().into()) }
