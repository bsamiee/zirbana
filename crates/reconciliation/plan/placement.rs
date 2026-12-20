use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::TerminationReason;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana_document::application::App;
use zirbana_document::catalog::{Member, MemberOverride, interface};
use zirbana_document::category::{Category, Served};
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, On, Place, Route, RouteAddress, Scheduling, Target};
use zirbana_document::error::{By, Field, Refusal, Row, Subject, grouped, repeated};
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::{Id, Kind, ProcessReference, Thing, ZoneId};
use zirbana_document::names::{Domain, Name};

use crate::keep::kept;
use crate::network::{PrivatePath, Routes};
use crate::resources::{Resources, Run, processes, twice};
use crate::scheduling::{Compute, Workload};
use crate::services::{Placed, collisions, connection_copies, instances, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub fqdn: Domain,
    pub route: Route,
}

impl Routed {
    fn resolve(environment: &Environment, route: Route) -> Result<Option<Self>, Refusal> {
        environment.route_address(&route).map(|address| address.map(|RouteAddress { zone, subdomain, fqdn }| Self { zone, subdomain, fqdn, route }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement<Machines = Id<{ Kind::Machine }>, Processes = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub resources: Resources<Machines, Placed<Machines>>,
    pub processes: Vec<Run<Processes>>,
    pub routes: Vec<Routed>,
    pub ingress: Option<Id<{ Kind::Machine }>>,
    pub(super) private_paths: Routes,
    pub(super) pending_disk: BTreeSet<Name>,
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
    pub fn paths_between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> core::slice::Iter<'_, PrivatePath> { self.private_paths.between(source, destination).iter() }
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
    fn routes(document: &Document, environment: &Environment) -> (Vec<Routed>, Vec<Refusal>) {
        let host = |route: &Routed| (route.route.visibility, route.fqdn.clone());
        let key = |route: &Routed| Subject::from(Row::Route { zone: route.zone.clone(), subdomain: route.subdomain.clone(), path: None });
        let hosted = |scope: &Environment| {
            let implicit = runs(&document.apps, scope).into_iter().filter_map(|app| {
                let (process, _) = app.processes().filter(|(_, process)| app.serving_port(process).is_some()).exactly_one().ok()?;
                Some(Route { target: Target::Process(ProcessReference { app: app.id.clone(), process: process.clone() }), .. })
            });
            let resolve = |route| Routed::resolve(scope, route);
            let (stated, refused): (Vec<_>, Vec<_>) = scope.routes.iter().cloned().map(resolve).partition_result();
            let stated = stated.into_iter().flatten().collect::<Vec<_>>();
            let hosts = stated.iter().map(|route| &route.fqdn).collect::<BTreeSet<_>>();
            let (derived, faults): (Vec<_>, Vec<_>) = implicit.map(resolve).partition_result();
            let derived = derived.into_iter().flatten().filter(|route| !hosts.contains(&route.fqdn)).collect::<Vec<_>>();
            (stated, derived, refused.into_iter().chain(faults))
        };
        let (stated, derived, refused) = hosted(environment);
        let derived_conflicts = repeated(derived.iter().filter_map(|route| match &route.route.target {
            Target::Process(reference) => Some((host(route), Subject::Process(reference.clone()))),
            Target::Container(_) | Target::Identity => None,
        }));
        let route_path = |route: &Routed| route.route.path.clone().filter(|path| *path != zirbana_document::process::HttpPath::from_static("/"));
        let explicit = grouped::<_, _, Vec<_>>(stated.iter().map(|route| ((host(route), route_path(route)), [route])));
        let explicit_conflicts = explicit.into_iter().filter_map(|((domain, path), routes)| {
            let [first, _second, ..] = routes.as_slice() else { return None };
            let mut by = NEBTreeSet::new(Subject::from(Row::Route { zone: first.zone.clone(), subdomain: first.subdomain.clone(), path }));
            by.extend(routes.into_iter().filter_map(|route| match &route.route.target {
                Target::Process(process) => Some(Subject::Process(process.clone())),
                Target::Container(container) => Some(Subject::from(container)),
                Target::Identity => None,
            }));
            Some((domain, by))
        });
        let held = stated.iter().chain(&derived).map(|route| (host(route), key(route))).collect::<BTreeMap<_, _>>();
        let within = Subject::from(&environment.id);
        let elsewhere = document.environments.iter().filter(|other| other.id != environment.id).flat_map(|other| {
            let (configured, inferred, _) = hosted(other);
            configured.into_iter().chain(inferred).map(move |route| (host(&route), [Subject::from(&other.id)]))
        });
        let owners = grouped::<_, _, BTreeSet<_>>(held.keys().map(|domain| (domain.clone(), [within.clone()])).chain(elsewhere));
        let cross = owners.into_iter().filter_map(|(domain, owners)| {
            let subject = held.get(&domain)?.clone();
            let by = NEBTreeSet::try_from_set(owners).filter(|owners| owners.len().get() > 1)?;
            Some(Refusal::Duplicate { subject, by })
        });
        let same = derived_conflicts.into_iter().chain(explicit_conflicts).filter_map(|(domain, by)| Some(Refusal::Duplicate { subject: held.get(&domain)?.clone(), by }));
        let faults = refused.chain(same).chain(cross).collect();
        (stated.into_iter().chain(derived).collect(), faults)
    }
    let within = Subject::from(&environment.id);
    let backend = twice(Subject::Backend, Field::Forms, document.forms.iter().map(zirbana_document::provider::Form::serves));
    let forms = twice(within.clone(), Field::Forms, environment.forms.iter().map(zirbana_document::provider::Form::serves));
    let members = twice(within.clone(), Field::Members, overrides(&environment.members).map(|(category, _)| Served::Category(category)));
    let doubled = iter::chain(backend, forms).chain(members);
    let rows = grouped::<_, _, Vec<_>>(environment.place.iter().map(|row| (&row.thing, [row])));
    let here = runs(&document.apps, environment);
    let (processes, running) = processes(environment, &rows, &here);
    let copies = grouped::<_, _, Vec<_>>(processes.iter().map(|run| (&run.process.app, [(&run.once, run.on.count())])));
    let (shares, requested) = requested(here.iter().copied(), &within, |app| connection_copies(copies.get(&app.id).into_iter().flatten().copied()));
    match environment.scheduling {
        Scheduling::Cluster => {
            let (_, _, runtime) = kept(&environment.containers, &environment.daemons, Os::Linux, Scope::System, &within, |_, _| Ok(()));
            let clustered = Refusal::Unhonored { subject: within.into(), field: Field::Scheduling, by: By::Cluster, within: Subject::Backend.into() };
            let (_, clashes) = routes(document, environment);
            Err(NEVec::from((clustered, doubled.chain(requested).chain(runtime).chain(running).chain(clashes).collect())))
        }
        Scheduling::Machine => {
            let machine = |thing: &Thing, subject: &Subject| {
                landed_on(environment, rows.get(thing).and_then(|rows| rows.first().copied()), |field, by| Refusal::Unhonored {
                    subject: subject.clone().into(),
                    field,
                    by,
                    within: within.clone().into(),
                })
            };
            let (containers, daemons, held) = kept(&environment.containers, &environment.daemons, Os::Linux, Scope::System, &within, machine);
            let (instances, placing) = instances(document, environment, shares);
            let (routes, clashes) = routes(document, environment);
            let names = collisions(&instances, &within);
            let refused = doubled.chain(held).chain(requested).chain(placing).chain(clashes).chain(running).chain(names).collect();
            let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
            NEVec::try_from_vec(refused).map_or(
                Ok(Placement {
                    resources: Resources { containers, daemons, instances },
                    processes,
                    routes,
                    ingress,
                    private_paths: Routes::default(),
                    pending_disk: BTreeSet::new(),
                    demands: BTreeMap::new(),
                    termination: None,
                }),
                Err,
            )
        }
    }
}

pub(crate) fn landing<R>(environment: &Environment, row: Option<&Place>, refused: impl Fn(Field, By) -> R) -> Result<Candidates, R> {
    let machines = match row.and_then(|place| place.on.as_ref()) {
        Some(On::Machines(on)) => Some(on.clone().into_nonempty_iter().collect()),
        None => NEBTreeSet::try_from_set(environment.machines.iter().map(|machine| machine.id.clone()).collect()),
        Some(On::Form(form)) => return Err(refused(Field::On, By::Form(Box::new(form.clone())))),
    }
    .ok_or_else(|| refused(Field::Machines, By::NoMachine))?;
    let replicas = match row {
        Some(place) => place.replicas.map_or(Replicas::Every, Replicas::Count),
        None => Replicas::Count(NonZero::<u16>::MIN),
    };
    Ok(Candidates { machines, replicas })
}

pub(crate) fn landed_on<R>(environment: &Environment, row: Option<&Place>, refused: impl Fn(Field, By) -> R) -> Result<Candidates, R> {
    let candidates = landing(environment, row, &refused)?;
    match candidates.count() {
        1 => Ok(candidates),
        _ => Err(refused(Field::Replicas, By::Copies)),
    }
}

pub(crate) fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> {
    apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect()
}

pub(crate) fn serving(members: &[MemberOverride], category: Category) -> Option<(Category, Member)> { overrides(members).find(|(of, _)| *of == category).or_else(|| interface(category).instance) }

pub(crate) fn overrides(members: &[MemberOverride]) -> impl Iterator<Item = (Category, Member)> { members.iter().flat_map(|member| member.targets().iter().copied()) }
