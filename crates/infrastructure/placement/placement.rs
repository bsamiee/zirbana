use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana::app::App;
use zirbana::daemon::Scope;
pub use zirbana::environment::AddressedRoute;
use zirbana::environment::{Environment, Scheduling};
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::Name;
use zirbana::network::check_operators;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Target;

use crate::catalog::ServiceEngine;
use crate::connection::{Binding, Bindings};
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::{PlacementConflict, none};
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run, duplicate_hosted_services, processes};
use crate::scheduling::{Choice, Workloads};
use crate::selection::Selection;
use crate::services::{Instance, InstancePlacement, NativeNames, ServicePlacement, collisions, connection_copies, duplicate_self_hosted_services, instances};
use crate::supervision::supervised;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement<Machines = Id<{ Kind::Machine }>, Processes = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub resources: Resources<Machines, InstancePlacement<Machines>>,
    pub processes: Vec<Run<Processes>>,
    pub routes: Vec<AddressedRoute>,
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
        let connected = apps.iter().flat_map(|app| {
            let sources = self.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.keys()).collect_vec();
            let served = bindings
                .resolve(app)
                .filter_map(|(_, _, binding)| if let Ok(Binding::Service(service)) = binding { Some((service.instance.placed.machine()?, service.instance.name())) } else { None });
            sources.into_iter().cartesian_product(served.collect_vec())
        });
        grouped(connected.filter(|(source, (target, _))| source != target).map(|(source, (target, instance))| ([source, target], [instance])))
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
    let (processes, running) = processes(environment, &here);
    let copies = grouped::<_, _, Vec<_>>(processes.iter().map(|run| (&run.process.app, [(&run.trigger, run.on.count())])));
    let (containers, daemons, held) = supervised(&environment.containers, &environment.daemons, Os::Linux, Scope::System, |workload| candidates_for(environment, &workload, 1));
    let (instances, placing) = instances(document, environment, native, here.iter().copied(), |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
    let (routes, clashes) = routes(document, environment);
    let clustered = (environment.scheduling == Scheduling::Cluster).then(|| root.key("scheduling").refuse("this release schedules on `machine` alone"));
    let duplicates = duplicate_hosted_services(&Site::from(Subject::Backend), &document.hosted)
        .into_iter()
        .chain(duplicate_hosted_services(&root, &environment.hosted))
        .chain(duplicate_self_hosted_services(&root, &environment.self_hosted));
    let operators = check_operators(&root, environment, environment.public_ingress(&routes));
    let collisions = collisions(&instances, &within);
    none(duplicates.chain(operators).chain(clustered).chain(running).chain(held).chain(placing).chain(clashes).chain(collisions))?;
    let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
    let resources = Resources { containers, daemons, instances };
    let mut dependencies = Dependencies::new(here, &resources);
    let answered = routes.iter().filter_map(|routed| Some(Link::new(target(routed)?, Relation::Configures, Segment::Route(routed.address.fqdn.clone()))));
    let entered = routes.iter().filter_map(|routed| Some(Link::new(Segment::Route(routed.address.fqdn.clone()), Relation::RunsOn, ingress.as_ref()?)));
    dependencies.links.extend(answered.chain(entered));
    let (selection, refused, paths, workloads) = (Selection::default(), BTreeMap::new(), Routes::default(), Workloads::default());
    Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused, choices: BTreeMap::new(), paths, termination: None, workloads })
}

fn routes(document: &Document, environment: &Environment) -> (Vec<AddressedRoute>, Vec<Refusal>) {
    let claim = |route: &AddressedRoute| (route.route.visibility, route.address.fqdn.clone());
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

pub(crate) fn target(AddressedRoute { route, .. }: &AddressedRoute) -> Option<Address> {
    match &route.target {
        Target::Declared(address) => Some(address.clone()),
        Target::Identity => None,
    }
}

pub(crate) fn candidates_for(environment: &Environment, workload: &Workload, most: usize) -> Result<Candidates, Refusal> {
    let list = Site::from(&environment.id).key("place");
    let row = environment.place.iter().enumerate().find(|(_, row)| row.workload == *workload).map(|(index, row)| (list.index(index), row));
    candidates(environment, workload, row.as_ref().map(|(at, row)| (at, *row)), most)
}

pub(crate) fn candidates(environment: &Environment, workload: &impl core::fmt::Display, row: Option<(&Site, &Place)>, most: usize) -> Result<Candidates, Refusal> {
    let machines = match row.and_then(|(_, row)| row.on.as_ref()) {
        Some(on) => on.clone().into_nonempty_iter().collect(),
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
