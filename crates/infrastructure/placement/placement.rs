use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use validated::Validated;
use zirbana::daemon::{Daemon, HostDuty, Supervision};
use zirbana::declaration::Lookup;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::Workload;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::route::Ingress;
use zirbana::values::View;
use zirbana::volume::{Access, Volume};
use zirbana::{app::process::Lifecycle, app::process::Process, container::Container};
use zirbana::{names::Name, project::Document, quantities::Size};
use zirbana_service_manager::supervision::{Manager, Restart, Scope, Start};

use crate::candidates::{Assignment, Candidates, Copies, Located, Stage, candidates};
use crate::catalog::interface;
use crate::dependencies::Dependencies;
use crate::errors::{Interruption, PlacementConflict};
use crate::inventory::Compute;
use crate::links::{Link, Relation};
use crate::resources::{Resources, Run, runs};
use crate::scheduling::{Choice, Occupancy, Reserved, Unmet, proxy};
use crate::selection::Selection;
use crate::services::{Hosting, Instance, NativeNames, Share, collisions, instances, local_instances, reverse_proxy};
use crate::supervision::{resolve_container, resolve_daemon};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INTENTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent<On: Stage = Candidates> {
    pub resources: Resources<On>,
    pub processes: Vec<Run<On>>,
    pub routes: Vec<Addressed>,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub dependencies: Dependencies,
}

impl<On: Stage> Intent<On> {
    pub fn run(&self, process: &Address) -> Option<&Run<On>> { self.processes.iter().find(|run| run.address() == *process) }

    pub fn container(&self, container: &Address) -> Option<&Container<Lifecycle<NonZero<u16>>, On::Program>> {
        self.resources.containers.iter().find(|declared| Address::from(&declared.id) == *container)
    }

    pub fn daemon(&self, daemon: &Address) -> Option<&Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On::Program>> {
        self.resources.daemons.iter().find(|declared| Address::from(&declared.id) == *daemon)
    }

    pub fn instance(&self, address: &Address) -> Option<&Instance<On::Server>> { self.resources.instances.iter().find(|instance| instance.address().contains(address)) }

    pub fn is_routed(&self, workload: &Address) -> bool { self.routes_to(workload).next().is_some() }

    pub fn routes_to<'intent>(&'intent self, workload: &Address) -> impl Iterator<Item = &'intent Addressed> + Clone {
        self.routes.iter().filter(move |routed| routed.route.target.declared() == Some(workload))
    }

    pub fn places(&self) -> impl Iterator<Item = (Address, &dyn Located)> {
        let Resources { containers, daemons, instances, volumes } = &self.resources;
        let processes = self.processes.iter().map(|run| (run.address(), &run.on as &dyn Located));
        let containers = containers.iter().map(|container| (Address::from(&container.id), &container.on as &dyn Located));
        let daemons = daemons.iter().map(|daemon| (Address::from(&daemon.id), &daemon.on as &dyn Located));
        let instances = instances.iter().map(|instance| (instance.address(), &instance.hosting as &dyn Located));
        let volumes = volumes.iter().map(|volume| (Address::from(&volume.id), &volume.on as &dyn Located));
        processes.chain(containers).chain(daemons).chain(instances).chain(volumes)
    }

    pub fn on(&self, workload: &Address) -> Assignment { self.places().filter(|(placed, _)| workload.contains(placed)).flat_map(|(_, held)| held.places().0).collect() }

    pub fn programs<H>(&self, server: &Instance<H>) -> BTreeSet<Address> {
        let sources = server.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
        self.dependencies.consumers().filter(|(program, resource)| program.kind() != Kind::App && sources.contains(resource)).map(|(program, _)| program.clone()).collect()
    }

    pub(crate) fn retained(&self, includes: impl Fn(&Address) -> bool) -> Self {
        Self {
            resources: self.resources.retained(&includes),
            processes: self.processes.iter().filter(|run| includes(&run.address())).cloned().collect(),
            routes: self.routes.iter().filter(|routed| routed.route.target.declared().is_none_or(&includes) || includes(&Segment::Route(routed.hostname.clone()).into())).cloned().collect(),
            entrances: self.entrances.clone(),
            dependencies: self.dependencies.clone(),
        }
    }
}

impl Intent<()> {
    pub fn local(document: &Document, manager: Manager, native: &NativeNames) -> Result<Self, NEVec<Refusal>> {
        let (view, local) = (View { document, environment: None }, &document.local);
        let (mut instances, refused) = local_instances(document, native);
        let is_fronted = instances.iter().any(|instance| instance.hosting.is_runnable() && interface(instance.category).is_proxied);
        instances.extend(is_fronted.then(|| reverse_proxy(None, |engine| engine)));
        let refused = refused.into_iter().chain(collisions(&instances, &Subject::Local)).chain(view.undeclared_mounts());
        let refused = refused.map(Err).collect::<Validated<(), _>>();
        let daemons = local.daemons.iter().map(|daemon| resolve_daemon(daemon, manager, Scope::User)).collect();
        let (containers, volumes) = (local.containers.iter().map(resolve_container).collect(), local.volumes.clone());
        let resources = refused.map2(daemons, |(), daemons| Resources { containers, daemons, instances, volumes }).ok()?;
        let (processes, dependencies) = (runs(&document.apps).collect(), Dependencies::new(view, &resources));
        Ok(Self { resources, processes, routes: Vec::new(), entrances: BTreeSet::new(), dependencies })
    }
}

impl Intent {
    pub fn named(view: View<'_>, native: &NativeNames) -> Result<Self, NEVec<Refusal>> {
        let unnamed = || NEVec::new(view.site().refuse("has no machines to choose from. Name an environment"));
        let environment = view.environment.ok_or_else(unnamed)?;
        let on = |workload: Workload, is_movable: bool| {
            let copies = environment.rule(&workload).map_or(Copies::ONE, |rule| Copies::from(&rule.replicas));
            let (targets, is_movable) = (view.targets(&workload), is_movable && copies != Copies::Each);
            let is_portable = matches!(workload.declared().map(Address::kind), Some(Kind::Process | Kind::Volume));
            let only = environment.clusters.iter().exactly_one().ok().filter(|_| is_portable && targets.is_none());
            let found = candidates(environment, &workload, targets, copies, |machine| is_movable || machine.is_permanent());
            found.or_else(|refusal| only.map(|cluster| Candidates { copies, ..Candidates::on(cluster.id.clone()) }).ok_or(refusal))
        };
        let running_on = |workload: Workload, process: &Process| on(workload, !process.run.is_task() && process.mounts.values().all(|volume| environment.is_shared(volume)));
        let containers = environment.containers.iter().map(|stated| on((&stated.id).into(), false).map(|on| Container { on, ..resolve_container(stated) }));
        let daemons = environment.daemons.iter().map(|stated| {
            let held = resolve_daemon(stated, Manager::Systemd, Scope::System);
            held.map2(Validated::from(on((&stated.id).into(), false)), |held, on| Daemon { on, ..held })
        });
        let (routes, unaddressed) = view.addressed_routes();
        let routes = routes.into_iter().map(|(_, route)| route).collect_vec();
        let answering = &routes.iter().filter_map(|routed| routed.route.target.declared()).collect::<BTreeSet<_>>();
        let running = view.apps().flat_map(|app| {
            app.processes().map(move |(name, process)| {
                let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
                let published = process.port.filter(|_| !environment.preview && !answering.contains(&Address::from(&reference)));
                let (on, process) = (running_on((&reference).into(), process), environment.sized(&reference, process));
                on.map(|on| Run { published, on, ..Run::of(app, reference, &process) })
            })
        });
        let running = running.collect::<Validated<Vec<_>, _>>();
        let copies = running.iter().flatten().map(|run| ((run.process.app.name(), &run.process.process), run.on.count())).collect::<BTreeMap<_, _>>();
        let (instances, placing) = instances(view, environment, native, |app, name| copies.get(&(app, name)).copied().unwrap_or_default());
        let volumes = environment.volumes.iter().map(|volume| {
            let on = on((&volume.id).into(), false).and_then(|on| match volume.disk().and_then(|disk| environment.disks.find(disk)) {
                None => Ok(on),
                Some(disk) if on.machines().any(|machine| *machine == disk.on) => Ok(Candidates::on(disk.on.clone())),
                Some(disk) => Err(Site::from(&volume.id).key("storage").refuse(format!("`{}` attaches to `{}`, outside this volume's placement", disk.id, disk.on))),
            });
            on.map(|on| Volume { on, ..volume.clone() })
        });
        let proxies = environment.machines.iter().map(|machine| reverse_proxy(Some(machine.id.name()), |engine| Hosting::self_hosted(engine, Candidates::on(machine.id.clone()))));
        let named = instances.iter().cloned().chain(proxies).collect_vec();
        let refused = placing.into_iter().chain(unaddressed).chain(collisions(&named, &Subject::from(&environment.id)));
        let volumes = refused.map(Err).chain(volumes).collect::<Validated<Vec<_>, _>>();
        let resolved = volumes.map4(containers.collect(), daemons.collect(), running, |volumes, containers, daemons, processes| (Resources { containers, daemons, instances, volumes }, processes));
        let (resources, processes) = resolved.ok()?;
        let entrances = environment.ingress.iter().flat_map(Ingress::machines).cloned().collect::<BTreeSet<_>>();
        let mut dependencies = Dependencies::new(view, &resources);
        dependencies.links.extend(routes.iter().flat_map(|Addressed { hostname, route, .. }| {
            let address = Segment::Route(hostname.clone());
            let served = route.target.declared().map(|workload| Link::new(workload.clone(), Relation::Serves, address.clone()));
            iter::chain(served, entrances.iter().map(move |machine| Link::new(address.clone(), Relation::RunsOn, machine)))
        }));
        Ok(Self { resources, processes, routes, entrances, dependencies })
    }

    pub(crate) fn assigned(self, occupancy: &Occupancy, assigned: &BTreeMap<Address, Assignment>, relays: &BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>) -> Intent<Assignment> {
        let Resources { containers, daemons, instances, volumes } = self.resources;
        let on = |workload: Address| occupancy.hosts(assigned, &workload).next().cloned();
        let instances = instances.into_iter().filter_map(|instance| instance.assigned(|instance| occupancy.hosts(assigned, instance).cloned().collect())).collect_vec();
        let fronts = occupancy.fronts(assigned, &instances);
        let proxies = fronts.keys().map(|on| reverse_proxy(Some(on.name()), |engine| Hosting::Machines { engine, on: NEBTreeSet::new(on.clone()) }));

        let volumes = volumes.into_iter().filter_map(|volume| {
            let id = Address::from(&volume.id);
            let is_shared = volume.access != Access::SingleMachine && !occupancy.is_clustered(&id);
            let clients = self.dependencies.links().iter().filter(|link| is_shared && link.to == id).map(|link| &link.from);
            let mounted = clients.flat_map(|client| occupancy.mounts(assigned, volume.shared_filesystem(), client));
            let on = mounted.chain(occupancy.served(assigned, &id).filter(|_| !is_shared)).unique().map(|target| (target.clone(), 1)).collect::<Assignment>();
            (is_shared || !on.0.is_empty()).then_some(Volume { on, ..volume })
        });
        let resources = Resources {
            containers: containers.into_iter().filter_map(|container| Some(Container { on: on((&container.id).into())?, ..container })).collect(),
            daemons: daemons.into_iter().filter_map(|daemon| Some(Daemon { on: on((&daemon.id).into())?, ..daemon })).collect(),
            instances: instances.into_iter().chain(proxies).collect(),
            volumes: volumes.collect(),
        };

        let fronted = fronts.iter().flat_map(|(on, workloads)| workloads.iter().map(move |workload| Link::new(workload.clone(), Relation::Configures, proxy(on))));
        let relayed = relays.iter().flat_map(|(database, on)| on.iter().map(move |on| Link::new(database.clone(), Relation::Configures, Address::from(on).child(HostDuty::OutboxRelay.into()))));
        let standing = assigned.iter().filter(|(workload, _)| workload.kind() != Kind::Machine).flat_map(|(workload, on)| {
            let targets = on.0.iter().filter(|(target, copies)| **copies > 0 || target.try_as_cluster_ref().is_some());
            targets.map(move |(target, _)| Link::new(workload.clone(), Relation::RunsOn, target))
        });
        let mut dependencies = self.dependencies;
        dependencies.links.extend(fronted.chain(relayed).chain(standing));
        Intent {
            resources,
            processes: self.processes.into_iter().filter_map(|run| Some(Run { on: assigned.get(&run.address())?.clone(), ..run })).collect(),
            routes: self.routes.into_iter().filter(|routed| routed.route.target.declared().is_none_or(|workload| assigned.contains_key(workload))).collect(),
            entrances: self.entrances,
            dependencies,
        }
    }
}

// --- [PLACEMENTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Deref, derive_more::DerefMut)]
pub struct Placement {
    #[deref]
    #[deref_mut]
    pub intent: Intent<Assignment>,
    pub relays: BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>,
    pub selection: Selection,
    pub refused: BTreeMap<Address, NEVec<PlacementConflict>>,
    pub unmet: BTreeMap<Address, Unmet>,
    pub choices: BTreeMap<Address, Choice>,
    pub joined: BTreeSet<(Address, Address)>,
    pub memory: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>>,
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, Reserved>,
    pub interruption: Option<Interruption>,
    pub(crate) occupancy: Occupancy,
    pub(crate) occupied: BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>>,
}

impl Placement {
    pub fn runs_on<'placement>(&'placement self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> + use<'placement> {
        let target = ComputeTarget::from(machine.clone());
        self.processes.iter().filter_map(move |run| Some((run, run.on.on(&target)?)))
    }

    pub fn fronted(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<&Address> {
        let proxy = proxy(machine);
        let configuring = self.dependencies.links().iter().filter(|link| link.relation == Relation::Configures && link.to == proxy);
        configuring.map(|link| &link.from).filter(|workload| workload.kind() == Kind::Process).collect()
    }

    pub fn relays_to(&self, server: &Instance<Hosting>) -> BTreeSet<&Id<{ Kind::Machine }>> {
        let sources = server.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
        let sending = self.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && sources.contains(&link.to));
        sending.filter_map(|link| self.relays.get(&link.from)).flatten().collect()
    }

    pub fn connections(&self) -> BTreeMap<[&Id<{ Kind::Machine }>; 2], BTreeSet<&Name>> {
        let machines = |program: &Address| {
            let alone = self.container(program).map(|container| &container.on).or_else(|| self.daemon(program).map(|daemon| &daemon.on));
            self.run(program).into_iter().flat_map(|run| run.on.machines()).chain(alone)
        };
        let joined = self.resources.instances.iter().flat_map(|instance| {
            let programs = self.programs(instance);
            let dialing = programs.iter().flat_map(machines).chain(self.relays_to(instance)).collect::<BTreeSet<_>>();
            let pairs = dialing.into_iter().cartesian_product(instance.hosting.machines()).filter(|(source, target)| source != target);
            pairs.map(|pair| (<[_; 2]>::from(pair), [instance.name()])).collect_vec()
        });
        grouped(joined)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana::route::Addressed;
