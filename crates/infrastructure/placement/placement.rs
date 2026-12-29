use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{NEBTreeSet, NEVec};
use validated::Validated;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::values::View;
use zirbana::volume::{self, Volume};
use zirbana::{container::Container, daemon::Daemon, environment::Environment};
use zirbana::{names::Name, project::Document, quantities::Size};
use zirbana_service_manager::supervision::Scope;

use crate::catalog::{Routing, ServiceEngine, interface, service_memory};
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::PlacementConflict;
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run, runs};
use crate::scheduling::{Choice, Workloads};
use crate::selection::Selection;
use crate::services::{Instance, InstancePlacement, NativeNames, ServicePlacement, Share, collisions, instances, local_instances, reverse_proxy, unresolved};
use crate::supervision::{resolve_container, resolve_daemon};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent<M = Candidates, P = InstancePlacement<Candidates>> {
    pub resources: Resources<M, P>,
    pub processes: Vec<Run<M>>,
    pub routes: Vec<Addressed>,
    pub ingress: Option<Id<{ Kind::Machine }>>,
    pub dependencies: Dependencies,
}

impl Intent<(), ServiceEngine> {
    pub fn local(document: &Document, os: Os, native: &NativeNames) -> Result<Self, NEVec<Refusal>> {
        let (view, local) = (View { document, environment: None }, &document.local);
        let (mut instances, refused) = local_instances(document, native);
        let is_fronted = instances.iter().any(|instance| instance.placed.is_runnable() && interface(instance.category).routing == Routing::Proxied);
        instances.extend(is_fronted.then(|| reverse_proxy(None, |engine| engine)));
        let refused = refused.into_iter().chain(unresolved(view)).chain(collisions(&instances, &Subject::Local)).chain(volume::unmounted(view));
        let refused = refused.map(Err).collect::<Validated<(), _>>();
        let daemons = local.daemons.iter().map(|daemon| resolve_daemon(daemon, os, Scope::User)).collect();
        let (containers, volumes) = (local.containers.iter().map(resolve_container).collect(), local.volumes.clone());
        let resources = refused.map2(daemons, |(), daemons| Resources { containers, daemons, instances, volumes }).ok()?;
        let (processes, dependencies) = (runs(&document.apps).collect(), Dependencies::new(view, &resources));
        Ok(Self { resources, processes, routes: Vec::new(), ingress: None, dependencies })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, InstancePlacement>,
    pub processes: Vec<Run>,
    pub routes: Vec<Addressed>,
    pub ingress: Option<Id<{ Kind::Machine }>>,
    pub dependencies: Dependencies,
    pub selection: Selection,
    pub refused: BTreeMap<Address, NEVec<PlacementConflict>>,
    pub choices: BTreeMap<Address, Choice>,
    pub paths: Routes,
    pub termination: Option<TerminationReason>,
    pub(crate) workloads: Workloads,
}

impl Placement {
    #[must_use]
    pub fn path(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Option<&PrivatePath> { self.paths.between(source, destination).first() }

    #[must_use]
    pub fn is_routed(&self, workload: &Address) -> bool { self.routes_to(workload).next().is_some() }

    pub fn routes_to<'placement>(&'placement self, workload: &Address) -> impl Iterator<Item = &'placement Addressed> + Clone {
        self.routes.iter().filter(move |routed| routed.route.target.declared() == Some(workload))
    }

    #[must_use]
    pub fn instance(&self, address: &Address) -> Option<&Instance<InstancePlacement>> { self.resources.instances.iter().find(|instance| instance.address().contains(address)) }

    #[must_use]
    pub fn service_memory(&self, instance: &Address, capacity: Option<Size>) -> Option<Size> {
        let service = self.resources.instances.iter().find(|held| held.address() == *instance)?;
        self.budget(service, &self.workloads, capacity)
    }

    pub(crate) fn budget(&self, service: &Instance<InstancePlacement>, workloads: &Workloads, capacity: Option<Size>) -> Option<Size> {
        let engine = service.placed.engine()?;
        service.memory.or_else(|| {
            let least = service_memory(service.category, engine)?;
            let available = capacity.filter(|_| engine == ServiceEngine::Postgres).zip(service.placed.machine());
            let free = available.and_then(|(Size(total), machine)| {
                let servers = self.resources.instances.iter().filter(|held| held.memory.is_none() && held.placed.engine() == Some(engine) && held.placed.machine() == Some(machine));
                total.get().saturating_sub(workloads.memory_on(machine)).checked_div(servers.count() as u64)
            });
            Some(Size(least.0.saturating_add(free.unwrap_or_default())))
        })
    }

    pub fn runs_on<'placement>(&'placement self, machine: &'placement Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> {
        self.processes.iter().filter_map(move |run| Some((run, *run.on.get(machine)?)))
    }

    #[must_use]
    pub fn connections(&self) -> BTreeMap<[&Id<{ Kind::Machine }>; 2], BTreeSet<&Name>> {
        let servers = self.resources.instances.iter().filter_map(|instance| Some((instance.placed.machine()?, instance)));
        let servers = servers.flat_map(|(on, instance)| instance.shares.iter().flat_map(Share::sources).map(move |source| (source, (on, instance.name())))).collect::<BTreeMap<_, _>>();
        let processes = self.processes.iter().flat_map(|run| [Address::from(&run.process.app), Address::from(&run.process)].into_iter().map(move |address| (address, run.on.keys())));
        let containers = self.resources.containers.iter().map(|container| (Address::from(&container.id), [&container.on]));
        let daemons = self.resources.daemons.iter().map(|daemon| (Address::from(&daemon.id), [&daemon.on]));
        let consumers = grouped::<_, _, BTreeSet<_>>(processes).into_iter().chain(containers.chain(daemons).map(|(name, on)| (name, on.into()))).collect::<BTreeMap<_, _>>();
        let links = self.dependencies.connections().filter_map(|(program, resource)| Some((consumers.get(program)?, *servers.get(resource)?)));
        let crossed = links.flat_map(|(machines, (target, instance))| machines.iter().copied().filter(move |&source| source != target).map(move |source| ([source, target], [instance])));
        grouped(crossed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates {
    pub machines: NEBTreeSet<Id<{ Kind::Machine }>>,
    pub replicas: Replicas,
}

impl Candidates {
    #[must_use]
    pub fn count(&self) -> usize {
        match self.replicas {
            Replicas::Each => self.machines.len().get(),
            Replicas::Count(count) => count.get().into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment, native: &NativeNames) -> Result<Intent, NEVec<Refusal>> {
    let view = View { document, environment: Some(environment) };
    let on = |workload: Workload| candidates(environment, &workload, environment.place.iter().find(|row| row.workload == workload));
    let containers = environment.containers.iter().map(|stated| on((&stated.id).into()).map(|on| Container { on, ..resolve_container(stated) }));
    let daemons = environment.daemons.iter().map(|stated| {
        let held = resolve_daemon(stated, Os::Linux, Scope::System);
        held.map2(Validated::from(on((&stated.id).into())), |held, on| Daemon { on, ..held })
    });
    let (routes, unaddressed) = environment.addressed_routes(&document.apps);
    let routes = routes.into_iter().map(|(_, route)| route).collect_vec();
    let answering = &routes.iter().filter_map(|routed| routed.route.target.declared()).collect::<BTreeSet<_>>();
    let running = view.apps().flat_map(|app| {
        app.processes().map(move |(name, process)| {
            let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
            let published = process.port.filter(|_| !environment.preview && !answering.contains(&Address::from(&reference)));
            let (on, process) = (on((&reference).into()), environment.sized(&reference, process));
            on.map(|on| Run { published, on, ..Run::of(app, reference, &process) })
        })
    });
    let running = running.collect::<Validated<Vec<_>, _>>();
    let copies = running.iter().flatten().map(|run| ((run.process.app.name(), &run.process.process), run.on.count())).collect::<BTreeMap<_, _>>();
    let (instances, placing) = instances(document, environment, native, |app, name| copies.get(&(app, name)).copied().unwrap_or_default());
    let disks = environment.disks.iter().map(|disk| (&disk.id, disk)).collect::<BTreeMap<_, _>>();
    let volumes = environment.volumes.iter().map(|volume| {
        let at = || Site::from(&volume.id).key("disk");
        let on = on((&volume.id).into()).and_then(|on| match &volume.disk {
            Some(id) => match disks.get(id) {
                Some(disk) if disk.detached || disk.filesystem.is_none() => Err(at().refuse(format!("`{id}` needs an attached filesystem"))),
                Some(disk) if on.machines.contains(&disk.on) => Ok(Candidates { machines: NEBTreeSet::new(disk.on.clone()), replicas: Replicas::default() }),
                Some(disk) => Err(at().refuse(format!("`{id}` attaches to `{}`, outside this volume's placement", disk.on))),
                None => Err(at().refuse(format!("no `{id}` is declared here"))),
            },
            None => Ok(on),
        });
        on.map(|on| Volume { on, ..volume.clone() })
    });
    let refused = placing.into_iter().chain(unresolved(view)).chain(unaddressed).chain(collisions(&instances, &Subject::from(&environment.id)));
    let volumes = refused.map(Err).chain(volumes).collect::<Validated<Vec<_>, _>>();
    let resolved = volumes.map4(containers.collect(), daemons.collect(), running, |volumes, containers, daemons, processes| (Resources { containers, daemons, instances, volumes }, processes));
    let (resources, processes) = resolved.ok()?;
    let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
    let mut dependencies = Dependencies::new(view, &resources);
    dependencies.links.extend(routes.iter().flat_map(|routed| {
        let route = Segment::Route(routed.address.fqdn.clone());
        let entered = ingress.as_ref().map(|machine| Link::new(route.clone(), Relation::RunsOn, machine));
        routed.route.target.declared().map(|workload| Link::new(workload.clone(), Relation::Serves, route)).into_iter().chain(entered)
    }));
    Ok(Intent { resources, processes, routes, ingress, dependencies })
}

pub(crate) fn candidates(environment: &Environment, workload: &impl core::fmt::Display, row: Option<&Place>) -> Result<Candidates, Refusal> {
    let machines = match row.and_then(|row| row.on.as_ref()) {
        Some(on) => on.iter().cloned().collect(),
        None => environment.machines.iter().map(|machine| machine.id.clone()).collect(),
    };
    let machines = NEBTreeSet::try_from_set(machines).ok_or_else(|| Site::from(&environment.id).key("machines").refuse(format!("no machine runs {workload}")))?;
    Ok(Candidates { machines, replicas: row.map_or_default(|row| row.replicas) })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana::route::Addressed;
