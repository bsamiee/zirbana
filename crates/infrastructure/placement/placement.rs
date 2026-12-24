use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana::daemon::Scope;
pub use zirbana::environment::AddressedRoute;
use zirbana::environment::{Environment, Scheduling};
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Place, PlacementTarget, WorkloadSelector};
use zirbana::network::check_operators;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::route::Target;

use crate::address::Address;
use crate::dependencies::{Dependencies, Link, Relation};
use crate::errors::{PlacementConflict, none};
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run, duplicate_hosted_services, processes};
use crate::scheduling::model::Workloads;
use crate::selection::Selection;
use crate::services::{InstancePlacement, collisions, connection_copies, duplicate_self_hosted_services, instances};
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
    pub(crate) paths: Routes,
    pub(crate) workloads: Workloads,
    pub(crate) termination: Option<TerminationReason>,
}

impl<Machines, Processes> Placement<Machines, Processes> {
    #[must_use]
    pub const fn paths(&self) -> &Routes { &self.paths }
}

impl Placement {
    #[must_use]
    pub const fn termination(&self) -> Option<TerminationReason> { self.termination }

    #[must_use]
    pub fn path(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Option<&PrivatePath> { self.paths.between(source, destination).first() }

    pub fn runs_on<'placement>(&'placement self, machine: &'placement Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'placement Run, NonZero<usize>)> {
        self.processes.iter().filter_map(move |run| Some((run, *run.on.get(machine)?)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates {
    pub machines: NEBTreeSet<Id<{ Kind::Machine }>>,
    pub replicas: Replicas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replicas {
    Every,
    Count(NonZero<u16>),
}

impl Candidates {
    #[must_use]
    pub fn count(&self) -> usize {
        match self.replicas {
            Replicas::Every => self.machines.len().get(),
            Replicas::Count(count) => NonZero::<usize>::from(count).get(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment) -> Result<Placement<Candidates, Candidates>, NEVec<Refusal>> {
    let (root, within) = (Site::from(&environment.id), Subject::from(&environment.id));
    let here = document.apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect_vec();
    let (processes, running) = processes(environment, &here);
    let copies = grouped::<_, _, Vec<_>>(processes.iter().map(|run| (&run.process.app, [(&run.once, run.on.count())])));
    let (containers, daemons, held) = supervised(&environment.containers, &environment.daemons, Os::Linux, Scope::System, |workload| candidates_for(environment, &workload, 1));
    let (instances, placing) = instances(document, environment, here.iter().copied(), |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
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
    let answered = routes.iter().filter_map(|routed| Some(Link::new(target(routed)?, Relation::Configures, &routed.address.fqdn)));
    let entered = routes.iter().filter_map(|routed| Some(Link::new(&routed.address.fqdn, Relation::RunsOn, ingress.as_ref()?)));
    dependencies.links.extend(answered.chain(entered));
    let (selection, refused, paths, workloads) = (Selection::default(), BTreeMap::new(), Routes::default(), Workloads::default());
    Ok(Placement { resources, processes, routes, ingress, dependencies, selection, refused, paths, workloads, termination: None })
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
        Target::Process(process) => Some(process.into()),
        Target::Container(container) => Some(container.into()),
        Target::Identity => None,
    }
}

pub(crate) fn candidates_for(environment: &Environment, workload: &WorkloadSelector, most: usize) -> Result<Candidates, Refusal> {
    let list = Site::from(&environment.id).key("place");
    let row = environment.place.iter().enumerate().find(|(_, row)| row.workload == *workload).map(|(index, row)| (list.index(index), row));
    candidates(environment, workload, row.as_ref().map(|(at, row)| (at, *row)), most)
}

pub(crate) fn candidates(environment: &Environment, workload: &impl core::fmt::Display, row: Option<(&Site, &Place)>, most: usize) -> Result<Candidates, Refusal> {
    let machines = match row.map(|(at, row)| (at, &row.on)) {
        Some((_, Some(PlacementTarget::Machines(on)))) => on.clone().into_nonempty_iter().collect(),
        Some((at, Some(PlacementTarget::Hosted(offering)))) => return Err(at.key("on").refuse(format!("{offering} does not run {workload}"))),
        Some((_, None)) | None => NEBTreeSet::try_from_set(environment.machines.iter().map(|machine| machine.id.clone()).collect())
            .ok_or_else(|| Site::from(&environment.id).key("machines").refuse(format!("no machine runs {workload}")))?,
    };
    let replicas = row.map_or(Replicas::Count(NonZero::<u16>::MIN), |(_, row)| row.replicas.map_or(Replicas::Every, Replicas::Count));
    let candidates = Candidates { machines, replicas };
    let copies = candidates.count();
    match row {
        Some((at, ..)) if copies > most => Err(at.key("replicas").refuse(format!("{copies} copies of {workload}, which runs as one"))),
        _ => Ok(candidates),
    }
}
