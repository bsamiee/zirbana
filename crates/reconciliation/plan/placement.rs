use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana_document::application::App;
use zirbana_document::catalog::{Member, MemberOverride, interface};
use zirbana_document::category::{Category, Served};
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, On, Place, Route, Scheduling, Target, answered};
use zirbana_document::error::{By, Field, Refusal, Row, Subject, grouped, repeated};
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::{Id, Kind, ProcessReference, Thing, ZoneId};
use zirbana_document::names::{Domain, Name};

use crate::instances::{Hosting, Placed, collisions, instances};
use crate::keep::kept;
use crate::network::{PrivatePath, Routes};
use crate::processes::{Run, processes};
use crate::resources::{Resources, split, twice};
use crate::shares::requested;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub route: Route,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement<Machines = Id<{ Kind::Machine }>, Processes = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub resources: Resources<Machines, Placed<Machines>>,
    pub processes: Vec<Run<Processes>>,
    pub routes: Vec<Routed>,
    pub ingress: Option<Id<{ Kind::Machine }>>,
    pub(super) private_paths: Routes,
    pub(super) pending_disk: BTreeSet<Name>,
}

impl<M, P> Placement<M, P> {
    #[must_use]
    pub const fn paths(&self) -> &Routes { &self.private_paths }

    #[must_use]
    pub const fn pending_disk(&self) -> &BTreeSet<Name> { &self.pending_disk }

    #[must_use]
    pub fn path(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Option<&PrivatePath> { self.private_paths.path(source, destination) }
}

impl Placement {
    pub fn runs_on<'a>(&'a self, machine: &'a Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'a Run, NonZero<usize>)> {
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
            Replicas::Count(count) => usize::from(count.get()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment) -> Result<Placement<Candidates, Candidates>, NEVec<Refusal>> {
    fn routes<'document>(document: &'document Document, environment: &'document Environment) -> (Vec<Routed>, impl Iterator<Item = Refusal>) {
        let Document { apps, environments, .. } = document;
        let key = |stated: &Routed| Subject::from(Row::Route { zone: stated.zone.clone(), subdomain: stated.subdomain.clone(), path: None });
        let address = |of: &Environment, route: Route| match answered(of, &route) {
            Ok(name) => (name.map(|(zone, subdomain)| Routed { zone, subdomain, route }), Vec::new()),
            Err(refused) => (None, vec![refused]),
        };
        let hosted = |of: &Environment| {
            let ported = runs(apps, of).into_iter().filter_map(|app| match &app.processes.iter().filter(|(_, process)| process.serving_port().is_some()).collect::<Vec<_>>() {
                [(process, _)] => Some(Route { target: Target::Process(ProcessReference { app: app.id.clone(), process: (*process).clone() }), .. }),
                [] | [_, _, ..] => None,
            });
            let (mut stated, mut unstated) = split(of.routes.iter().cloned().map(|route| address(of, route)));
            let addressed = stated.iter().map(key).collect::<BTreeSet<_>>();
            let (derived, underived) = split(ported.map(|route| {
                let (at, refused) = address(of, route);
                (at.filter(|held| !addressed.contains(&key(held))), refused)
            }));
            let duplicates = repeated(derived.iter().filter_map(|routed| match &routed.route.target {
                Target::Process(reference) => Some((key(routed), Subject::Process(reference.clone()))),
                Target::Container(_) | Target::Identity => None,
            }))
            .into_iter()
            .map(|(subject, by)| Refusal::Duplicate { subject, by });
            let held = iter::chain(addressed, derived.iter().map(key)).collect::<BTreeSet<_>>();
            unstated.extend(underived.into_iter().chain(duplicates));
            stated.extend(derived);
            (held, stated, unstated)
        };
        let within = Subject::from(&environment.id);
        let (held, routes, refused) = hosted(environment);
        let elsewhere = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| hosted(other).0.into_iter().map(|at| (at, [Subject::from(&other.id)])));
        let holders = grouped::<_, _, Vec<_>>(held.into_iter().map(|at| (at, [within.clone()])).chain(elsewhere));
        let clashes = holders.into_iter().filter(move |(_, holding)| holding.contains(&within)).filter_map(|(subject, holding)| {
            let by = NEBTreeSet::try_from_set(holding.into_iter().collect()).filter(|owners| owners.len().get() > 1)?;
            Some(Refusal::Duplicate { subject, by })
        });
        (routes, iter::chain(refused, clashes))
    }
    let within = Subject::from(&environment.id);
    let backend = twice(Subject::Backend, Field::Forms, document.forms.iter().map(zirbana_document::provider::Form::serves));
    let forms = twice(within.clone(), Field::Forms, environment.forms.iter().map(zirbana_document::provider::Form::serves));
    let members = twice(within.clone(), Field::Members, overrides(&environment.members).map(|(category, _)| Served::Category(category)));
    let doubled = iter::chain(backend, forms).chain(members);
    let rows = grouped::<_, _, Vec<_>>(environment.place.iter().map(|row| (&row.thing, [row])));
    let here = runs(&document.apps, environment);
    let (processes, running) = processes(environment, &rows, &here);
    let copies = grouped::<_, _, Vec<_>>(processes.iter().map(|run| (&run.process.app, [run.on.count()])));
    let (shares, requested) = requested(here.iter().copied(), &within, |app| copies.get(&app.id).into_iter().flatten().sum());
    match environment.scheduling {
        Scheduling::Cluster => {
            let (_, _, daemons) = kept(&[], &environment.daemons, Os::Linux, Scope::System, &within, |_, _| Ok(()));
            let clustered = Refusal::Unhonored { subject: within.into(), field: Field::Scheduling, by: By::Cluster, within: Subject::Backend.into() };
            Err(NEVec::from((clustered, doubled.chain(requested).chain(daemons).collect())))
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
            let names = collisions(&instances, &within, |placed| matches!(placed.form, Hosting::Machine { .. }));
            let proxy = interface(Category::ReverseProxy).instance.into_iter().filter_map(|(category, _)| {
                let name = zirbana_document::catalog::instance(category);
                let fronts =
                    instances.iter().any(|instance| matches!((interface(instance.category).routing, &instance.placed.form), (zirbana_document::catalog::Routing::Proxied, Hosting::Machine { .. })));
                let declared = instances.iter().find(|instance| instance.name() == &name)?;
                let id = declared.declared()?;
                fronts
                    .then(|| {
                        let by = [within.clone(), Subject::from(id)].into_iter().collect();
                        Some(Refusal::Duplicate { subject: Subject::from(id), by: NEBTreeSet::try_from_set(by)? })
                    })
                    .flatten()
            });
            let refused = doubled.chain(held).chain(requested).chain(placing).chain(clashes).chain(running).chain(names).chain(proxy).collect();
            let ingress = environment.ingress.as_ref().map(|edge| edge.machine.clone());
            NEVec::try_from_vec(refused)
                .map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes, ingress, private_paths: Routes::default(), pending_disk: BTreeSet::new() }), Err)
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

pub(crate) fn overrides(members: &[MemberOverride]) -> impl Iterator<Item = (Category, Member)> {
    members
        .iter()
        .flat_map(|stated| match stated {
            MemberOverride::Rustfs => &[(Category::ObjectStorage, Member::Rustfs)][..],
            MemberOverride::Redis => &[(Category::Cache, Member::Redis), (Category::KeyValue, Member::Redis)][..],
        })
        .copied()
}
