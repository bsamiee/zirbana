use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use nonempty_collections::{NEBTreeSet, NEVec, nev};
use zirbana_catalog::{Member, interface};
use zirbana_document::{App, Document, Environment, On, Place, Route, Scheduling, Target, answered};
use zirbana_types::{By, Category, Domain, Field, Id, Kind, Os, ProcessReference, Refusal, Restart, Row, Scope, Start, Subject, Thing, ZoneId, grouped};

use crate::instances::{Hosting, Instance, Placed, instances};
use crate::keep::kept;
use crate::processes::{Run, processes};
use crate::shares::requested;
use crate::{Keep, Resources, split};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Routed {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub route: Route,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Placed>,
    pub processes: Vec<Run>,
    pub routes: Vec<Routed>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    fn twice<T>(stated: impl ExactSizeIterator<Item = T>) -> bool
    where T: Ord {
        let count = stated.len();
        stated.collect::<BTreeSet<_>>().len() < count
    }
    fn routes<'document>(document: &'document Document, environment: &'document Environment) -> (Vec<Routed>, impl Iterator<Item = Refusal>) {
        let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments } = document;
        let key = |stated: &Routed| Subject::from(Row::Route { zone: stated.zone.clone(), subdomain: stated.subdomain.clone(), path: None });
        let hosted = |of: &Environment| {
            let address = |route: Route| match answered(of, &route) {
                Ok(name) => (name.map(|(zone, subdomain)| Routed { zone, subdomain, route }), Vec::new()),
                Err(refused) => (None, vec![refused]),
            };
            let ported = runs(apps, of).into_iter().filter_map(|app| match &app.processes.iter().filter(|(_, process)| process.port.is_some()).collect::<Vec<_>>() {
                [(process, _)] => Some(Route { target: Target::Process(ProcessReference { app: app.id.clone(), process: (*process).clone() }), .. }),
                [] | [_, _, ..] => None,
            });
            let (stated, unstated) = split(of.routes.iter().cloned().map(&address));
            let addressed = stated.iter().map(key).collect::<BTreeSet<_>>();
            let (derived, underived) = split(ported.map(|route| {
                let (at, refused) = address(route);
                (at.filter(|held| !addressed.contains(&key(held))), refused)
            }));
            let held = iter::chain(addressed, derived.iter().map(key)).collect::<Vec<_>>();
            (held, iter::chain(stated, derived).collect::<Vec<_>>(), iter::chain(unstated, underived).collect::<Vec<_>>())
        };
        let within = Subject::from(&environment.id);
        let (held, routes, refused) = hosted(environment);
        let elsewhere = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| hosted(other).0.into_iter().map(|at| (at, [Subject::from(&other.id)])));
        let holders = grouped::<_, _, Vec<_>>(held.into_iter().map(|at| (at, [within.clone()])).chain(elsewhere));
        let crowded = holders.into_iter().filter(move |(_, holding)| holding.len() > 1 && holding.contains(&within));
        let clashes = crowded.filter_map(|(subject, holding)| NEBTreeSet::try_from_set(holding.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }));
        (routes, iter::chain(refused, clashes))
    }
    fn proxies<'environment>(environment: &'environment Environment, routes: &'environment [Routed]) -> impl Iterator<Item = Instance<Placed>> {
        let (category, member) = serving(&environment.members, Category::ReverseProxy);
        let served = environment.machines.iter().filter(|_| !routes.is_empty());
        served.map(move |machine| {
            let form = Hosting::Machine { member, on: machine.id.clone(), keep: Keep { start: Start::Boot, restart: Restart::Always, .. } };
            Instance { category, shares: Vec::new(), placed: Placed { id: None, form, .. } }
        })
    }
    let within = Subject::from(&environment.id);
    let doubled = [
        (Subject::Backend, Field::Forms, twice(document.forms.iter().map(|form| zirbana_providers::category(*form)))),
        (within.clone(), Field::Forms, twice(environment.forms.iter().map(|form| zirbana_providers::category(*form)))),
        (within.clone(), Field::Members, twice(environment.members.iter().map(|stated| membered(*stated).0))),
    ];
    let doubled = doubled.into_iter().filter_map(|(subject, field, repeated)| repeated.then_some(Refusal::Unhonored { subject, field, by: By::Twice }));
    let here = runs(&document.apps, environment);
    let (shares, requested) = requested(here.iter().copied());
    match environment.scheduling {
        Scheduling::Cluster => {
            let (_, _, daemons) = kept(&[], &environment.daemons, Os::Linux, Scope::System, |_| Ok(()));
            Err(NEVec::from((Refusal::Unhonored { subject: within, field: Field::Scheduling, by: By::Cluster }, doubled.chain(requested).chain(daemons).collect())))
        }
        Scheduling::Machine => {
            let machine = |thing: &Thing| landed_on(environment, row(environment, |stated| stated == thing));
            let (containers, daemons, held) = kept(&environment.containers, &environment.daemons, Os::Linux, Scope::System, machine);
            let (instances, placing) = instances(document, environment, shares);
            let (routes, clashes) = routes(document, environment);
            let (processes, running) = processes(environment, &here);
            let refused = doubled.chain(held).chain(requested).chain(placing).chain(clashes).chain(running).collect();
            let instances = iter::chain(instances, proxies(environment, &routes)).collect();
            NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
        }
    }
}

pub(crate) fn row(environment: &Environment, placed: impl Fn(&Thing) -> bool) -> Option<&Place> { environment.place.iter().find(|row| placed(&row.thing)) }

pub(crate) fn landing(environment: &Environment, row: Option<&Place>) -> Result<(NEVec<Id<{ Kind::Machine }>>, Option<NonZero<u16>>), Option<(Field, By)>> {
    let stated = row.map(|Place { thing: _, on, replicas }| (on.as_ref(), *replicas));
    match (stated, environment.machines.as_slice()) {
        (Some((Some(On::Machines(on)), replicas)), _) => Ok((on.clone(), replicas)),
        (Some((Some(On::Form(_)), _)), _) => Err(None),
        (Some((None, _)) | None, []) => Err(Some((Field::Machines, By::NoMachine))),
        (None, [_, _, ..]) => Err(Some((Field::Place, By::Several))),
        (Some((None, replicas)), [first, rest @ ..]) => Ok((NEVec::from((first.id.clone(), rest.iter().map(|machine| machine.id.clone()).collect())), replicas)),
        (None, [only]) => Ok((nev![only.id.clone()], None)),
    }
}

pub(crate) fn landed_on(environment: &Environment, row: Option<&Place>) -> Result<Id<{ Kind::Machine }>, Option<(Field, By)>> {
    let (on, replicas) = landing(environment, row)?;
    match (on.split_first(), replicas.map(NonZero::get)) {
        (_, Some(2..)) => Err(Some((Field::Replicas, By::Copies))),
        ((only, []), _) => Ok(only.clone()),
        ((_, [_, ..]), _) => Err(Some((Field::On, By::Choice))),
    }
}

pub(crate) fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> {
    apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect()
}

pub(crate) fn serving(members: &[zirbana_document::Member], category: Category) -> (Category, Member) {
    members.iter().map(|stated| membered(*stated)).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance)
}

pub(crate) const fn membered(stated: zirbana_document::Member) -> (Category, Member) {
    match stated {
        zirbana_document::Member::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    }
}
