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
use zirbana::environment::{Environment, Scheduling};
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::Name;
use zirbana::network::check_operators;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
pub use zirbana::route::Addressed;
use zirbana::route::Target;

use crate::catalog::ServiceEngine;
use crate::connection::{Binding, Bindings};
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::PlacementConflict;
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run, duplicate_hosted_services};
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
        let own = self.allocations().find(|allocation| allocation.workload == instance)?;
        let reserved = own.compute.memory.map_or(0, |Size(bytes)| bytes.get());
        let growing = self.resources.instances.iter().filter(|other| other.placed.engine() == Some(ServiceEngine::Postgres) && other.placed.machine() == Some(own.machine));
        let growing = growing.map(Instance::address).collect::<BTreeSet<_>>();
        let share = capacity.filter(|_| growing.contains(instance)).map_or(0, |Size(total)| {
            let beside = self.allocations().filter(|allocation| allocation.machine == own.machine);
            let held = beside.map(|allocation| allocation.compute.memory.map_or(0, |Size(bytes)| bytes.get()).saturating_mul(allocation.copies as u64));
            held.fold(total.get(), u64::saturating_sub) / growing.len() as u64
        });
        NonZero::new(reserved.saturating_add(share)).map(Size)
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
    let (root, within) = (Site::from(&environment.id), Subject::from(&environment.id));
    let here = document.apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect_vec();
    let on = |workload: Workload, most| Validated::from(candidates_for(environment, &workload, most));
    let containers = environment.containers.iter().map(|stated| container(stated).map2(on((&stated.id).into(), 1), |held, on| Container { on, ..held }));
    let daemons = environment.daemons.iter().map(|stated| {
        let held = daemon(stated, &environment.daemons, Os::Linux, Scope::System);
        held.map2(on((&stated.id).into(), 1), |held, on| Daemon { on, ..held })
    });
    let resolving = here.iter().flat_map(|app| {
        app.processes().map(move |(name, process)| {
            let most = if process.run.is_task() { 1 } else { usize::MAX };
            Run::of(app, name, process, Start::Boot).map2(on(Address::from(&app.id).child(Segment::Process(name.clone())).into(), most), |run, on| Run { on, ..run })
        })
    });
    let runs = resolving.collect::<Validated<Vec<_>, _>>();
    let copies = grouped::<_, _, Vec<_>>(runs.iter().flatten().map(|run| (&run.process.app, [(&run.trigger, run.on.count())])));
    let (instances, placing) = instances(document, environment, native, here.iter().copied(), |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
    let (routes, clashes) = routes(document, environment);
    let clustered = (environment.scheduling == Scheduling::Cluster).then(|| root.key("scheduling").refuse("this release schedules on `machine` alone"));
    let duplicates = duplicate_hosted_services(&Site::from(Subject::Backend), &document.hosted)
        .into_iter()
        .chain(duplicate_hosted_services(&root, &environment.hosted))
        .chain(duplicate_self_hosted_services(&root, &environment.self_hosted));
    let operators = check_operators(&root, environment, environment.public_ingress(&routes));
    let refused = duplicates.chain(operators).chain(clustered).chain(placing).chain(clashes).chain(collisions(&instances, &within));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    let resolved = refused.map4(containers.collect(), daemons.collect(), runs, |(), containers, daemons, processes| (Resources { containers, daemons, instances }, processes));
    let (resources, processes) = resolved.ok()?;
    let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
    let mut dependencies = Dependencies::new(here, &resources);
    dependencies.links.extend(routes.iter().flat_map(|routed| {
        let route = Segment::Route(routed.address.fqdn.clone());
        let entered = ingress.as_ref().map(|machine| Link::new(route.clone(), Relation::RunsOn, machine));
        target(routed).map(|answering| Link::new(answering, Relation::Configures, route)).into_iter().chain(entered)
    }));
    let (selection, paths, workloads) = (Selection::default(), Routes::default(), Workloads::default());
    Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused: BTreeMap::new(), choices: BTreeMap::new(), paths, termination: None, workloads })
}

fn routes(document: &Document, environment: &Environment) -> (Vec<Addressed>, Vec<Refusal>) {
    let claim = |route: &Addressed| (route.route.visibility, route.address.fqdn.clone());
    let (here, refused) = environment.addressed_routes(&document.apps);
    let held = here.iter().map(|(at, route)| (claim(route), at)).rev().collect::<BTreeMap<_, _>>();
    let elsewhere = document
        .environments
        .iter()
        .filter(|other| other.id != environment.id)
        .flat_map(|other| other.addressed_routes(&document.apps).0.into_iter().map(|(at, route)| (claim(&route), at)).collect::<BTreeMap<_, _>>());
    let foreign = elsewhere.filter(|(host, _)| held.contains_key(host)).collect_vec();
    let own = held.iter().map(|(host, at)| (host.clone(), (*at).clone()));
    let across = repeated(iter::chain(foreign, own), |(_, host)| format!("`{host}` answers in more than one environment"));
    (here.into_iter().map(|(_, route)| route).collect(), iter::chain(refused, across).collect())
}

pub(crate) fn target(Addressed { route, .. }: &Addressed) -> Option<Address> {
    match &route.target {
        Target::Declared(address) => Some(address.clone()),
        Target::Identity => None,
    }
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
