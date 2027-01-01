use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use validated::Validated;
use zirbana::View;
use zirbana::daemon::{Daemon, HostDuty};
use zirbana::declaration::Lookup;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Ingress};
use zirbana::volume::{Access, Volume};
use zirbana::{app::App, app::process::Process, container::Container};
use zirbana::{names::Name, project::Document, quantities::Size};
use zirbana_service_manager::supervision::{Manager, Scope};

use crate::candidates::{Assignment, Candidates, Copies, Located, Stage, candidates};
use crate::catalog::interface;
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::{Interruption, PlacementConflict};
use crate::inventory::Compute;
use crate::resources::{Resources, Run, runs};
use crate::scheduling::{Allocation, Choice, Occupancy, Unmet, proxy};
use crate::selection::Selection;
use crate::services::{Hosting, Instance, NativeNames, ServicePlacement, Share, collisions, instances, reverse_proxy};
use crate::supervision::resolve_daemon;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent<On: Stage = Candidates> {
    pub resources: Resources<On>,
    pub processes: Vec<Run<On>>,
    pub routes: Vec<Addressed>,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub dependencies: Dependencies,
}

impl Intent<()> {
    pub fn local(document: &Document, manager: Manager, native: &NativeNames) -> Result<Self, NEVec<Refusal>> {
        let (view, environment) = (View::local(document), &document.local.environment);
        let (instances, refused) = instances(&view, native, |_, _| 1, |_, _, _| Ok(()));
        let mut instances = instances.into_iter().filter_map(|instance| Some(Instance { hosting: instance.hosting.engine()?, ..instance })).collect_vec();
        let is_fronted = instances.iter().any(|instance| interface(instance.category).is_proxied);
        instances.extend(is_fronted.then(|| reverse_proxy(None, |engine| engine)));
        let refused = refused.into_iter().chain(collisions(&instances, &view.site().subject)).chain(view.undeclared_mounts());
        let daemons = environment.daemons.iter().map(|daemon| resolve_daemon(daemon, manager, Scope::User)).collect();
        let (containers, volumes) = (environment.containers.clone(), environment.volumes.clone());
        let resources = refused.map(Err).collect::<Validated<(), _>>().map2(daemons, |(), daemons| Resources { containers, daemons, instances, volumes }).ok()?;
        let (processes, dependencies) = (runs(&document.apps).collect(), Dependencies::new(&view, &resources));
        Ok(Self { resources, processes, routes: Vec::new(), entrances: BTreeSet::new(), dependencies })
    }
}

impl Intent {
    pub fn named(view: &View<'_>, native: &NativeNames) -> Result<Self, NEVec<Refusal>> {
        let environment = view.environment;
        (!environment.is_local()).ok_or_else(|| NEVec::new(view.site().refuse("has no machines to choose from. Name an environment")))?;
        let on = |workload: Workload, is_movable: bool| {
            let replicas = environment.rule(&workload).map(|rule| &rule.replicas);
            let copies = |targets| replicas.map_or(Copies::ONE, |replicas| Copies::of(replicas, targets));
            let (targets, is_movable) = (view.targets(&workload), is_movable && replicas != Some(&Replicas::Each));
            let only = environment.clusters.iter().exactly_one().ok().filter(|_| workload.is_portable() && targets.is_none());
            let found = candidates(environment, &workload, targets, copies, |machine| is_movable || machine.is_permanent());
            found.or_else(|refusal| only.map(|cluster| Candidates { copies: copies(NonZero::<usize>::MIN), ..Candidates::on(cluster.id.clone()) }).ok_or(refusal))
        };
        let running_on = |workload: Workload, process: &Process| on(workload, !process.run.is_task() && process.mounts.values().all(|volume| environment.is_shared(volume)));
        let containers = environment.containers.iter().map(|stated| on((&stated.id).into(), false).map(|on| Container { on, ..stated.clone() }));
        let daemons = environment.daemons.iter().map(|stated| {
            let held = resolve_daemon(stated, Manager::Systemd, Scope::System);
            held.map2(Validated::from(on((&stated.id).into(), false)), |held, on| Daemon { on, ..held })
        });
        let routes = view.routes().cloned().collect_vec();
        let answering = &routes.iter().filter_map(|routed| routed.route.target.declared()).collect::<BTreeSet<_>>();
        let running = view.apps().flat_map(App::processes).map(|process| {
            let (address, rule) = (process.address(), environment.rule(&process.address().into()));
            let published = process.port.filter(|_| !environment.preview && !answering.contains(&address));
            running_on(address.into(), &process).map(|on| Run { published, on, ..Run::of(process, rule) })
        });
        let running = running.collect::<Validated<Vec<_>, _>>();
        let copies = running.iter().flatten().map(|run| ((run.process.app.name(), &run.process.process), run.on.copies.most.get())).collect::<BTreeMap<_, _>>();
        let members = |at: &Address, rule: Option<&Place>, copies| candidates(environment, at, rule.and_then(|rule| rule.on.as_ref()), |_| copies, Machine::is_permanent);
        let (instances, placing) = instances(view, native, |app, name| copies.get(&(app, name)).copied().unwrap_or_default(), members);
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
        let refused = placing.into_iter().chain(view.unaddressed().iter().cloned()).chain(collisions(&named, &Address::from(&environment.id)));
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

    pub(crate) fn assigned(self, occupancy: &Occupancy, relays: &BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>) -> Intent<Assignment> {
        let Resources { containers, daemons, instances, volumes } = self.resources;
        let on = |workload: Address| occupancy.hosts(&workload).next().cloned();
        let instances = instances.into_iter().filter_map(|instance| instance.assigned(|instance| occupancy.servers(instance))).collect_vec();
        let fronts = occupancy.fronts(&instances);
        let proxies = fronts.keys().map(|on| reverse_proxy(Some(on.name()), |engine| Hosting::Machines { engine, on: NEBTreeSet::new(on.clone()) }));

        let volumes = volumes.into_iter().filter_map(|volume| {
            let id = Address::from(&volume.id);
            let is_shared = volume.access != Access::SingleMachine && !occupancy.is_clustered(&id);
            let clients = self.dependencies.links().iter().filter(|link| is_shared && link.to == id).map(|link| &link.from);
            let mounted = clients.flat_map(|client| occupancy.mounts(volume.shared_filesystem(), client));
            let on = mounted.chain(occupancy.served(&id).filter(|_| !is_shared)).unique().map(|target| (target.clone(), 1)).collect::<Assignment>();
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
        let standing = occupancy.assigned().filter(|(workload, _)| workload.kind() != Kind::Machine).flat_map(|(workload, on)| {
            let targets = on.0.iter().filter(|(target, copies)| **copies > 0 || target.try_as_cluster_ref().is_some());
            targets.map(move |(target, _)| Link::new(workload.clone(), Relation::RunsOn, target))
        });
        let mut dependencies = self.dependencies;
        dependencies.links.extend(fronted.chain(relayed).chain(standing));
        Intent {
            resources,
            processes: self.processes.into_iter().filter_map(|run| Some(Run { on: occupancy.assignment(&run.address())?.clone(), ..run })).collect(),
            routes: self.routes.into_iter().filter(|routed| routed.route.target.declared().is_none_or(|workload| occupancy.assignment(workload).is_some())).collect(),
            entrances: self.entrances,
            dependencies,
        }
    }
}

impl<On: Stage> Intent<On> {
    pub fn run(&self, process: &Address) -> Option<&Run<On>> { self.processes.iter().find(|run| run.address() == *process) }
    pub fn container(&self, container: &Address) -> Option<&Container<On::Program>> { self.resources.containers.find(container) }
    pub fn daemon(&self, daemon: &Address) -> Option<&Daemon<Scope, On::Program>> { self.resources.daemons.find(daemon) }
    pub fn instance(&self, address: &Address) -> Option<&Instance<On::Server>> { self.resources.instances.iter().find(|instance| instance.address().contains(address)) }

    pub fn deferred(&self) -> impl Iterator<Item = Address> {
        let Resources { containers, daemons, .. } = &self.resources;
        let processes = self.processes.iter().map(|run| (run.address(), run.trigger.is_deferred()));
        let containers = containers.iter().map(|container| (Address::from(&container.id), container.run.is_deferred()));
        let daemons = daemons.iter().map(|daemon| (Address::from(&daemon.id), daemon.trigger().is_deferred()));
        processes.chain(containers).chain(daemons).filter(|(_, is_deferred)| *is_deferred).map(|(program, _)| program)
    }

    pub fn is_routed(&self, workload: &Address) -> bool { self.routes_to(workload).next().is_some() }

    pub fn routes_to<'intent>(&'intent self, workload: &Address) -> impl Iterator<Item = &'intent Addressed> + Clone {
        self.routes.iter().filter(move |routed| routed.route.target.declared() == Some(workload))
    }

    pub fn places(&self) -> impl Iterator<Item = (Address, Assignment)> {
        let Resources { containers, daemons, instances, volumes } = &self.resources;
        let processes = self.processes.iter().map(|run| (run.address(), run.on.places()));
        let containers = containers.iter().map(|container| (Address::from(&container.id), container.on.places()));
        let daemons = daemons.iter().map(|daemon| (Address::from(&daemon.id), daemon.on.places()));
        let instances = instances.iter().map(|instance| (instance.address(), instance.hosting.places()));
        let volumes = volumes.iter().map(|volume| (Address::from(&volume.id), volume.on.places()));
        processes.chain(containers).chain(daemons).chain(instances).chain(volumes)
    }

    pub fn on(&self, workload: &Address) -> Assignment { self.places().filter(|(placed, _)| workload.contains(placed)).flat_map(|(_, on)| on.0).collect() }

    pub(crate) fn retained(&self, includes: impl Fn(&Address) -> bool) -> Self {
        let Resources { containers, daemons, instances, volumes } = &self.resources;
        let resources = Resources {
            containers: containers.iter().filter(|container| includes(&(&container.id).into())).cloned().collect(),
            daemons: daemons.iter().filter(|daemon| includes(&(&daemon.id).into())).cloned().collect(),
            instances: instances.iter().filter(|instance| includes(&instance.address())).cloned().collect(),
            volumes: volumes.iter().filter(|volume| includes(&(&volume.id).into())).cloned().collect(),
        };
        Self {
            resources,
            processes: self.processes.iter().filter(|run| includes(&run.address())).cloned().collect(),
            routes: self.routes.iter().filter(|routed| routed.route.target.declared().is_none_or(&includes) || includes(&Segment::Route(routed.hostname.clone()).into())).cloned().collect(),
            entrances: self.entrances.clone(),
            dependencies: self.dependencies.clone(),
        }
    }
}

#[derive(Debug, Clone, derive_more::PartialEq, derive_more::Eq, derive_more::Deref, derive_more::DerefMut)]
pub struct Placement {
    #[deref]
    #[deref_mut]
    pub intent: Intent<Assignment>,
    pub relays: BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>,
    pub selection: Selection,
    pub refused: BTreeMap<Address, NEVec<PlacementConflict>>,
    pub unmet: BTreeMap<Address, Unmet>,
    pub choices: BTreeMap<Address, Choice>,
    pub memory: BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, Size>>,
    pub allocations: Vec<Allocation>,
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, Compute>,
    pub interruption: Option<Interruption>,
    #[eq(skip)]
    pub(crate) occupancy: Occupancy,
}

impl Placement {
    pub fn desired(&self, process: &Address) -> usize { self.unmet.get(process).map_or_else(|| self.on(process).copies(), |unmet| unmet.desired) }

    pub fn machines<'placement>(&'placement self, program: &Address) -> impl Iterator<Item = &'placement Id<{ Kind::Machine }>> + use<'placement> {
        let alone = self.container(program).map(|container| &container.on).or_else(|| self.daemon(program).map(|daemon| &daemon.on));
        self.run(program).into_iter().flat_map(|run| run.on.machines()).chain(alone)
    }

    pub fn runs_on<'placement>(&'placement self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> + use<'placement> {
        let target = ComputeTarget::from(machine.clone());
        self.processes.iter().filter_map(move |run| Some((run, run.on.on(&target)?)))
    }

    pub fn servers_on<'placement>(&'placement self, machine: &Name) -> impl Iterator<Item = &'placement Instance<Hosting>> + Clone {
        self.resources.instances.iter().filter(move |instance| instance.hosting.runs_on(machine))
    }

    pub fn fronted(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<&Address> {
        let proxy = proxy(machine);
        let configuring = self.dependencies.links().iter().filter(|link| link.relation == Relation::Configures && link.to == proxy);
        configuring.map(|link| &link.from).filter(|workload| workload.kind() == Kind::Process).collect()
    }

    pub fn dialed(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<&Address> {
        let dialing = self.dependencies.calls().filter(|(_, caller)| self.daemon(caller).is_some_and(|daemon| daemon.on == *machine));
        dialing.map(|(called, _)| called).collect()
    }

    pub fn relays_to(&self, server: &Instance<Hosting>) -> BTreeSet<&Id<{ Kind::Machine }>> {
        let sources = server.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
        let sending = self.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && sources.contains(&link.to));
        sending.filter_map(|link| self.relays.get(&link.from)).flatten().collect()
    }

    pub fn connections(&self) -> BTreeMap<[&Id<{ Kind::Machine }>; 2], BTreeSet<&Name>> {
        let joined = self.resources.instances.iter().flat_map(|instance| {
            let programs = self.dependencies.consumers(&instance.address()).into_iter();
            let dialing = programs.flat_map(|program| self.machines(program)).chain(self.relays_to(instance)).collect::<BTreeSet<_>>();
            let pairs = dialing.into_iter().cartesian_product(instance.hosting.machines()).filter(|(source, target)| source != target);
            pairs.map(|pair| (<[_; 2]>::from(pair), [instance.name()])).collect_vec()
        });
        grouped(joined)
    }
}
