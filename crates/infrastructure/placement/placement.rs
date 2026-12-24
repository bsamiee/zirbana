use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana::app::App;
use zirbana::daemon::Scope;
pub use zirbana::environment::AddressedRoute;
use zirbana::environment::{Environment, Scheduling};
use zirbana::errors::{Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{Place, PlacementTarget, WorkloadSelector};
use zirbana::network::check_operators;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};

use crate::keep::kept;
use crate::network::{PrivatePath, Routes};
use crate::resources::{Os, Resources, Run, duplicate_hosted_services, processes};
use crate::scheduling::{Compute, Workload};
use crate::services::{InstancePlacement, collisions, connection_copies, duplicate_self_hosted_services, instances};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement<Machines = Id<{ Kind::Machine }>, Processes = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub resources: Resources<Machines, InstancePlacement<Machines>>,
    pub processes: Vec<Run<Processes>>,
    pub routes: Vec<AddressedRoute>,
    pub ingress: Option<Id<{ Kind::Machine }>>,
    pub(super) private_paths: Routes,
    pub(super) demands: BTreeMap<Workload, (Compute, u64)>,
    pub(super) termination: Option<TerminationReason>,
}

impl<Machines, Processes> Placement<Machines, Processes> {
    #[must_use]
    pub const fn paths(&self) -> &Routes { &self.private_paths }

    #[must_use]
    pub const fn termination(&self) -> Option<TerminationReason> { self.termination }

    #[must_use]
    pub fn path(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Option<&PrivatePath> { self.private_paths.between(source, destination).first() }
}

impl Placement {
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
    let here = runs(&document.apps, environment);
    let (processes, running) = processes(environment, &here);
    let copies = grouped::<_, _, Vec<_>>(processes.iter().map(|run| (&run.process.app, [(&run.once, run.on.count())])));
    let (containers, daemons, held) = kept(&environment.containers, &environment.daemons, Os::Linux, Scope::System, |workload| candidates_for(environment, &workload, 1));
    let (instances, placing) = instances(document, environment, here, |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
    let (routes, clashes) = routes(document, environment);
    let clustered = (environment.scheduling == Scheduling::Cluster).then(|| root.key("scheduling").refuse("this release schedules on `machine` alone"));
    let mut refused = duplicate_hosted_services(&Site::from(Subject::Backend), &document.hosted);
    refused.extend(duplicate_hosted_services(&root, &environment.hosted));
    refused.extend(duplicate_self_hosted_services(&root, &environment.self_hosted));
    refused.extend(check_operators(&root, environment, environment.public_ingress(&routes)));
    refused.extend(clustered.into_iter().chain(running).chain(held).chain(placing).chain(clashes));
    refused.extend(collisions(&instances, &within));
    let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
    let resources = Resources { containers, daemons, instances };
    let placement = Placement { resources, processes, routes, ingress, private_paths: Routes::default(), demands: BTreeMap::new(), termination: None };
    NEVec::try_from_vec(refused).map_or(Ok(placement), Err)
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

pub(crate) fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> {
    apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect()
}
