use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::Workload;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::route::Ingress;
use zirbana::values::View;
use zirbana::volume::{Access, Volume};
use zirbana::{app::process::Process, container::Container, daemon::Daemon, environment::Environment};
use zirbana::{names::Name, project::Document, quantities::Size};
use zirbana_reachability::networks::Links;
use zirbana_service_manager::supervision::{Manager, Scope};

use crate::candidates::{Candidates, Copies, Places, candidates};
use crate::catalog::{ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::errors::{Interruption, PlacementConflict};
use crate::inventory::Compute;
use crate::links::{Link, Relation};
use crate::resources::{Resources, Run, runs};
use crate::scheduling::{Arrangement, Choice, Reserved, Unmet, proxy};
use crate::selection::Selection;
use crate::services::{Hosting, Instance, NativeNames, Share, collisions, instances, local_instances, reverse_proxy};
use crate::supervision::{resolve_container, resolve_daemon};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent<M = Candidates, H = Hosting<Candidates>> {
    pub resources: Resources<M, H>,
    pub processes: Vec<Run<M>>,
    pub routes: Vec<Addressed>,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub dependencies: Dependencies,
}

impl Intent<(), ServiceEngine> {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Hosting, BTreeSet<ComputeTarget>>,
    pub processes: Vec<Run>,
    pub routes: Vec<Addressed>,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub called: BTreeMap<Address, BTreeSet<ComputeTarget>>,
    pub relays: BTreeMap<Address, BTreeSet<Id<{ Kind::Machine }>>>,
    pub dependencies: Dependencies,
    pub selection: Selection,
    pub refused: BTreeMap<Address, NEVec<PlacementConflict>>,
    pub unmet: BTreeMap<Address, Unmet>,
    pub choices: BTreeMap<Address, Choice>,
    pub links: Links<Address>,
    pub memory: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, Size>>,
    pub reserved: BTreeMap<Id<{ Kind::Machine }>, Reserved>,
    pub interruption: Option<Interruption>,
    pub(crate) arrangement: Arrangement,
    pub(crate) occupied: BTreeMap<Id<{ Kind::Machine }>, BTreeMap<Address, (usize, Compute)>>,
}

impl Placement {
    #[must_use]
    pub fn is_routed(&self, workload: &Address) -> bool { self.routes_to(workload).next().is_some() }

    pub fn routes_to<'placement>(&'placement self, workload: &Address) -> impl Iterator<Item = &'placement Addressed> + Clone {
        self.routes.iter().filter(move |routed| routed.route.target.declared() == Some(workload))
    }

    #[must_use]
    pub fn instance(&self, address: &Address) -> Option<&Instance<Hosting>> { self.resources.instances.iter().find(|instance| instance.address().contains(address)) }

    pub fn runs_on<'placement>(&'placement self, machine: &'placement Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> {
        self.processes.iter().filter_map(move |run| Some((run, run.on.on(machine)?)))
    }

    #[must_use]
    pub fn fronted(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<&Address> {
        let proxy = proxy(machine);
        let configuring = self.dependencies.links().iter().filter(|link| link.relation == Relation::Configures && link.to == proxy);
        configuring.map(|link| &link.from).filter(|workload| workload.kind() == Kind::Process).collect()
    }

    #[must_use]
    pub fn connections(&self) -> BTreeMap<[&Id<{ Kind::Machine }>; 2], BTreeSet<&Name>> {
        let servers = self.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (on, instance)));
        let servers = grouped::<_, _, Vec<_>>(servers.flat_map(|(on, instance)| instance.shares.iter().flat_map(Share::sources).map(move |source| (source, [(on, instance.name())]))));
        let processes = self.processes.iter().flat_map(|run| [Address::from(&run.process.app), Address::from(&run.process)].into_iter().map(move |address| (address, run.on.hosts())));
        let containers = self.resources.containers.iter().map(|container| (Address::from(&container.id), [&container.on]));
        let daemons = self.resources.daemons.iter().map(|daemon| (Address::from(&daemon.id), [&daemon.on]));
        let relays = self.relays.iter().map(|(database, on)| (database.clone(), on.iter().collect()));
        let consumers = grouped::<_, _, BTreeSet<_>>(processes).into_iter().chain(containers.chain(daemons).map(|(name, on)| (name, on.into()))).chain(relays).collect::<BTreeMap<_, _>>();
        let relayed = self.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && self.relays.contains_key(&link.from)).map(|link| (&link.from, &link.to));
        let links = self.dependencies.connections().chain(relayed).filter_map(|(program, resource)| Some(consumers.get(program)?.iter().copied().cartesian_product(servers.get(resource)?)));
        grouped(links.flatten().filter(|(source, (target, _))| source != target).map(|(source, &(target, instance))| ([source, target], [instance])))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment, native: &NativeNames) -> Result<Intent, NEVec<Refusal>> {
    let view = View { document, environment: Some(environment) };
    let on = |workload: Workload, is_movable: bool| {
        let copies = environment.rule(&workload).map_or(Copies::ONE, |rule| Copies::from(&rule.replicas));
        let (targets, is_movable) = (view.targets(&workload), is_movable && copies != Copies::Each);
        let is_portable = matches!(workload.declared().map(Address::kind), Some(Kind::Process | Kind::Volume));
        let only = environment.clusters.iter().exactly_one().ok().filter(|_| is_portable && targets.is_none());
        let found = candidates(environment, &workload, targets, copies, |machine| is_movable || machine.is_permanent());
        found.or_else(|refusal| only.map(|cluster| Candidates { places: Places::Cluster(cluster.id.clone()), copies }).ok_or(refusal))
    };
    let is_shared = |id: &Id<{ Kind::Volume }>| environment.volumes.iter().any(|volume| volume.id == *id && volume.access != Access::SingleMachine);
    let running_on = |workload: Workload, process: &Process| on(workload, !process.run.is_task() && process.mounts.values().all(is_shared));
    let containers = environment.containers.iter().map(|stated| on((&stated.id).into(), false).map(|on| Container { on, ..resolve_container(stated) }));
    let daemons = environment.daemons.iter().map(|stated| {
        let held = resolve_daemon(stated, Manager::Systemd, Scope::System);
        held.map2(Validated::from(on((&stated.id).into(), false)), |held, on| Daemon { on, ..held })
    });
    let (routes, unaddressed) = environment.addressed_routes(&document.apps);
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
    let (instances, placing) = instances(document, environment, native, |app, name| copies.get(&(app, name)).copied().unwrap_or_default());
    let volumes = environment.volumes.iter().map(|volume| {
        let on = on((&volume.id).into(), false).and_then(|on| match volume.disk().and_then(|disk| environment.disk(disk)) {
            None => Ok(on),
            Some(disk) if on.machines().any(|machine| *machine == disk.on) => Ok(Candidates::on(disk.on.clone())),
            Some(disk) => Err(Site::from(&volume.id).key("storage").refuse(format!("`{}` attaches to `{}`, outside this volume's placement", disk.id, disk.on))),
        });
        on.map(|on| Volume { on, ..volume.clone() })
    });
    let refused = placing.into_iter().chain(unaddressed).chain(collisions(&instances, &Subject::from(&environment.id)));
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
    Ok(Intent { resources, processes, routes, entrances, dependencies })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana::route::Addressed;
