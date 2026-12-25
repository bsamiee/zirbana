use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use validated::Validated;
use zirbana::app::App;
use zirbana::app::process::Start;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
pub use zirbana::route::Addressed;
use zirbana::route::Target;

use crate::catalog::{ServiceEngine, service_memory};
use crate::connection::{Binding, Bindings};
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::PlacementConflict;
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run};
use crate::scheduling::{Choice, Workloads};
use crate::selection::Selection;
use crate::services::{Instance, InstancePlacement, NativeNames, ServicePlacement, collisions, connection_copies, duplicate_self_hosted_services, instances};
use crate::supervision::{container, daemon};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement<Machines = Id<{ Kind::Machine }>, Processes = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub resources: Resources<Machines, InstancePlacement<Machines>>,
    pub processes: Vec<Run<Processes>>,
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
    pub fn instance(&self, address: &Address) -> Option<&Instance<InstancePlacement>> { self.resources.instances.iter().find(|instance| instance.address().contains(address)) }

    #[must_use]
    pub fn service_memory(&self, instance: &Address, capacity: Option<Size>) -> Option<Size> {
        let least = self.resources.instances.iter().find(|held| held.address() == *instance).and_then(|held| service_memory(held.category, held.placed.engine()?));
        let own = self.allocations().find(|allocation| allocation.workload == instance);
        let grown = own.zip(capacity).and_then(|(own, Size(total))| {
            let servers = self.resources.instances.iter().filter(|held| held.placed.engine() == Some(ServiceEngine::Postgres) && held.placed.machine() == Some(own.machine));
            let servers = servers.map(Instance::address).collect::<BTreeSet<_>>();
            let free = total.get().saturating_sub(self.workloads.memory_on(own.machine)).checked_div(servers.len() as u64).filter(|_| servers.contains(instance))?;
            NonZero::new(own.compute.memory.map_or(0, |Size(bytes)| bytes.get()).saturating_add(free)).map(Size)
        });
        least.max(grown)
    }

    pub fn runs_on<'placement>(&'placement self, machine: &'placement Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> {
        self.processes.iter().filter_map(move |run| Some((run, *run.on.get(machine)?)))
    }

    #[must_use]
    pub fn connections<'placement>(&'placement self, apps: &'placement [App]) -> BTreeMap<[&'placement Id<{ Kind::Machine }>; 2], BTreeSet<&'placement Name>> {
        let bindings = Bindings::new(&self.resources.instances);
        grouped(apps.iter().flat_map(|app| {
            let served = bindings.resolve(app).filter_map(|(_, _, binding)| match binding {
                Ok(Binding::Service(service)) => Some((service.instance.placed.machine()?, service.instance.name())),
                Ok(Binding::Process(_)) | Err(_) => None,
            });
            served.flat_map(move |(target, instance)| {
                let sources = self.processes.iter().filter(move |run| run.process.app == app.id).flat_map(|run| run.on.keys());
                sources.filter(move |source| *source != target).map(move |source| ([source, target], [instance]))
            })
        }))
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
            Replicas::Count(count) => NonZero::<usize>::from(count).get(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment, native: &NativeNames) -> Result<Placement<Candidates, Candidates>, NEVec<Refusal>> {
    let within = Subject::from(&environment.id);
    let here = document.apps.iter().filter(|app| environment.runs(&app.id)).collect_vec();
    let on = |workload: Workload, most| Validated::from(candidates_for(environment, &workload, most));
    let containers = environment.containers.iter().map(|stated| container(stated).map2(on((&stated.id).into(), 1), |held, on| Container { on, ..held }));
    let daemons = environment.daemons.iter().map(|stated| {
        let held = daemon(stated, Os::Linux, Scope::System);
        held.map2(on((&stated.id).into(), 1), |held, on| Daemon { on, ..held })
    });
    let resolving = here.iter().flat_map(|app| {
        app.processes().map(move |(name, process)| {
            let most = if process.run.is_task() { 1 } else { usize::MAX };
            let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
            let (process, on) = (environment.sized(&reference, process), on((&reference).into(), most));
            Run::of(app, reference, &process, Start::Boot).map2(on, |run, on| Run { on, ..run })
        })
    });
    let runs = resolving.collect::<Validated<Vec<_>, _>>();
    let copies = grouped::<_, _, Vec<_>>(runs.iter().flatten().map(|run| (&run.process.app, [(&run.trigger, run.on.count())])));
    let (instances, placing) = instances(document, environment, native, here.iter().copied(), |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
    let (routes, unaddressed) = environment.addressed_routes(&document.apps);
    let routes = routes.into_iter().map(|(_, route)| route).collect_vec();
    let refused = placing.into_iter().chain(unaddressed).chain(collisions(&instances, &within));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    let resolved = refused.map4(containers.collect(), daemons.collect(), runs, |(), containers, daemons, processes| (Resources { containers, daemons, instances }, processes));
    let (resources, processes) = resolved.ok()?;
    let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
    let mut dependencies = Dependencies::new(here, &resources);
    dependencies.links.extend(routes.iter().flat_map(|routed| {
        let route = Segment::Route(routed.address.fqdn.clone());
        let entered = ingress.as_ref().map(|machine| Link::new(route.clone(), Relation::RunsOn, machine));
        routed.route.target.declared().map(|answering| Link::new(answering, Relation::Configures, route)).into_iter().chain(entered)
    }));
    let (selection, paths, workloads) = (Selection::default(), Routes::default(), Workloads::default());
    Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused: BTreeMap::new(), choices: BTreeMap::new(), paths, termination: None, workloads })
}

fn candidates_for(environment: &Environment, workload: &Workload, most: usize) -> Result<Candidates, Refusal> {
    let list = Site::from(&environment.id).key("place");
    let row = environment.place.iter().enumerate().find(|(_, row)| row.workload == *workload).map(|(index, row)| (list.index(index), row));
    candidates(environment, workload, row.as_ref().map(|(at, row)| (at, *row)), most)
}

pub(crate) fn candidates(environment: &Environment, workload: &impl core::fmt::Display, row: Option<(&Site, &Place)>, most: usize) -> Result<Candidates, Refusal> {
    let machines = match row.and_then(|(_, row)| row.on.as_ref()) {
        Some(on) => on.nonempty_iter().cloned().collect(),
        None => NEBTreeSet::try_from_set(environment.machines.iter().map(|machine| machine.id.clone()).collect())
            .ok_or_else(|| Site::from(&environment.id).key("machines").refuse(format!("no machine runs {workload}")))?,
    };
    let replicas = row.map_or_else(Replicas::default, |(_, row)| row.replicas);
    let candidates = Candidates { machines, replicas };
    let copies = candidates.count();
    match row {
        Some((at, ..)) if copies > most => Err(at.key("replicas").refuse(format!("{copies} copies of {workload}, which runs as one"))),
        _ => Ok(candidates),
    }
}
