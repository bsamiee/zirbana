use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeSet, NEVec, nev};
use zirbana_document::{
    App, By, Category, Document, Domain, Environment, Field, Id, Kind, Member, MemberOverride, On, Os, Place, ProcessReference, Refusal, Route, Routing, Row, Scheduling, Scope, Served, Subject,
    Target, Thing, ZoneId, answered, grouped, interface,
};

use crate::Resources;
use crate::instances::{Hosting, Instance, InstanceIdentity, Placed, collisions, instances};
use crate::keep::kept;
use crate::processes::{Run, processes};
use crate::resolution::{split, twice};
use crate::shares::requested;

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

pub(crate) struct MachinePlace<Machines> {
    pub(crate) on: Machines,
    pub(crate) replicas: Option<NonZero<u16>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    fn routes<'document>(document: &'document Document, environment: &'document Environment) -> (Vec<Routed>, impl Iterator<Item = Refusal>) {
        let Document { schema: _, backend: _, network: _, state: _, forms: _, local: _, apps, environments, timeout: _ } = document;
        let key = |stated: &Routed| Subject::from(Row::Route { zone: stated.zone.clone(), subdomain: stated.subdomain.clone(), path: None });
        let address = |of: &Environment, route: Route| match answered(of, &route) {
            Ok(name) => (name.map(|(zone, subdomain)| Routed { zone, subdomain, route }), Vec::new()),
            Err(refused) => (None, vec![refused]),
        };
        let hosted = |of: &Environment| {
            let ported = runs(apps, of).into_iter().filter_map(|app| match &app.processes.iter().filter(|(_, process)| process.port.is_some()).collect::<Vec<_>>() {
                [(process, _)] => Some(Route { target: Target::Process(ProcessReference { app: app.id.clone(), process: (*process).clone() }), .. }),
                [] | [_, _, ..] => None,
            });
            let (mut stated, mut unstated) = split(of.routes.iter().cloned().map(|route| address(of, route)));
            let addressed = stated.iter().map(key).collect::<BTreeSet<_>>();
            let (derived, underived) = split(ported.map(|route| {
                let (at, refused) = address(of, route);
                (at.filter(|held| !addressed.contains(&key(held))), refused)
            }));
            let held = iter::chain(addressed, derived.iter().map(key)).collect::<Vec<_>>();
            stated.extend(derived);
            unstated.extend(underived);
            (held, stated, unstated)
        };
        let within = Subject::from(&environment.id);
        let (held, routes, refused) = hosted(environment);
        let elsewhere = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| hosted(other).0.into_iter().map(|at| (at, [Subject::from(&other.id)])));
        let holders = grouped::<_, _, Vec<_>>(held.into_iter().map(|at| (at, [within.clone()])).chain(elsewhere));
        let crowded = holders.into_iter().filter(move |(_, holding)| holding.len() > 1 && holding.contains(&within));
        let clashes = crowded.filter_map(|(subject, holding)| NEBTreeSet::try_from_set(holding.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }));
        (routes, iter::chain(refused, clashes))
    }
    fn proxies<'environment>(environment: &'environment Environment, routes: &[Routed], instances: &[Instance<Placed>]) -> impl Iterator<Item = Instance<Placed>> + use<'environment> {
        let (category, member) = serving(&environment.members, Category::ReverseProxy);
        let fronted = instances.iter().any(|instance| match (interface(instance.category).routing, &instance.placed.form) {
            (Routing::Proxied, Hosting::Machine { member: _, on: _ }) => true,
            (Routing::Direct, Hosting::Machine { member: _, on: _ } | Hosting::Vendor(_)) | (Routing::Proxied, Hosting::Vendor(_)) => false,
        });
        let served = if fronted || !routes.is_empty() { environment.machines.as_slice() } else { &[] };
        let name = zirbana_document::instance(category);
        served.iter().map(move |machine| {
            let form = Hosting::Machine { member, on: machine.id.clone() };
            Instance { identity: InstanceIdentity::Derived(name.clone()), category, shares: Vec::new(), placed: Placed { form, .. } }
        })
    }
    let within = Subject::from(&environment.id);
    let backend = twice(Subject::Backend, Field::Forms, document.forms.iter().map(|form| zirbana_document::hosted(form).serves));
    let forms = twice(within.clone(), Field::Forms, environment.forms.iter().map(|form| zirbana_document::hosted(form).serves));
    let members = twice(within.clone(), Field::Members, environment.members.iter().map(|&stated| Served::Category(membered(stated).0)));
    let doubled = iter::chain(backend, forms).chain(members);
    let here = runs(&document.apps, environment);
    let (processes, running) = processes(environment, &here);
    let copies = processes.iter().fold(BTreeMap::<_, usize>::new(), |mut copies, run| {
        *copies.entry(&run.process.app).or_default() += run.on.iter().map(|(_, count)| count.get()).sum::<usize>();
        copies
    });
    let (shares, requested) = requested(here.iter().copied(), &within, |app| copies.get(&app.id).copied().unwrap_or_default());
    match environment.scheduling {
        Scheduling::Cluster => {
            let (_, _, daemons) = kept(&[], &environment.daemons, Os::Linux, Scope::System, &within, |_, _| Ok(()));
            let clustered = Refusal::Unhonored { subject: within.into(), field: Field::Scheduling, by: By::Cluster, within: Subject::Backend.into() };
            Err(NEVec::from((clustered, doubled.chain(requested).chain(daemons).collect())))
        }
        Scheduling::Machine => {
            let machine = |thing: &Thing, subject: &Subject| {
                landed_on(environment, row(environment, thing), |field, by| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() })
            };
            let (containers, daemons, held) = kept(&environment.containers, &environment.daemons, Os::Linux, Scope::System, &within, machine);
            let (instances, placing) = instances(document, environment, shares);
            let (routes, clashes) = routes(document, environment);
            let fronting = proxies(environment, &routes, &instances);
            let instances = iter::chain(instances, fronting).collect::<Vec<_>>();
            let names = collisions(&instances, &within, |placed| matches!(placed.form, Hosting::Machine { .. }));
            let refused = doubled.chain(held).chain(requested).chain(placing).chain(clashes).chain(running).chain(names).collect();
            NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
        }
    }
}

pub(crate) fn row<'environment>(environment: &'environment Environment, thing: &Thing) -> Option<MachinePlace<Option<&'environment NEVec<Id<{ Kind::Machine }>>>>> {
    environment.place.iter().filter(|place| place.thing == *thing).find_map(|Place { thing: _, on, replicas }| match on {
        Some(On::Machines(on)) => Some(MachinePlace { on: Some(on), replicas: *replicas }),
        None => Some(MachinePlace { on: None, replicas: *replicas }),
        Some(On::Form(_)) => None,
    })
}

pub(crate) fn landing<R>(
    environment: &Environment,
    row: Option<MachinePlace<Option<&NEVec<Id<{ Kind::Machine }>>>>>,
    refused: impl Fn(Field, By) -> R,
) -> Result<MachinePlace<NEVec<Id<{ Kind::Machine }>>>, R> {
    match (row, environment.machines.as_slice()) {
        (Some(MachinePlace { on: Some(on), replicas }), _) => Ok(MachinePlace { on: on.clone(), replicas }),
        (Some(MachinePlace { on: None, replicas: _ }) | None, []) => Err(refused(Field::Machines, By::NoMachine)),
        (None, [_, _, ..]) => Err(refused(Field::Place, By::Several)),
        (Some(MachinePlace { on: None, replicas }), [first, rest @ ..]) => Ok(MachinePlace { on: NEVec::from((first.id.clone(), rest.iter().map(|machine| machine.id.clone()).collect())), replicas }),
        (None, [only]) => Ok(MachinePlace { on: nev![only.id.clone()], replicas: None }),
    }
}

pub(crate) fn landed_on<R>(environment: &Environment, row: Option<MachinePlace<Option<&NEVec<Id<{ Kind::Machine }>>>>>, refused: impl Fn(Field, By) -> R) -> Result<Id<{ Kind::Machine }>, R> {
    let MachinePlace { on, replicas } = landing(environment, row, &refused)?;
    match (on.split_first(), replicas.map(NonZero::get)) {
        (_, Some(2..)) => Err(refused(Field::Replicas, By::Copies)),
        ((only, []), _) => Ok(only.clone()),
        ((_, [_, ..]), _) => Err(refused(Field::On, By::Choice)),
    }
}

pub(crate) fn runs<'document>(apps: &'document [App], environment: &Environment) -> Vec<&'document App> {
    apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).collect()
}

pub(crate) fn serving(members: &[MemberOverride], category: Category) -> (Category, Member) {
    members.iter().copied().map(membered).find(|(of, _)| *of == category).unwrap_or_else(|| interface(category).instance)
}

pub(crate) const fn membered(stated: MemberOverride) -> (Category, Member) {
    match stated {
        MemberOverride::Rustfs => (Category::ObjectStorage, Member::Rustfs),
    }
}
