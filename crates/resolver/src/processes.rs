//! Each process of a named environment's apps on the machines it runs on, each route of that environment, stated or derived, and the reverse
//! proxy on each machine a route lands on.

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeMap, NEBTreeSet};
use zirbana_catalog::{Category, interface};
use zirbana_document::{App, Container, Document, Environment, Process, Route, Target, Zone};
use zirbana_types::Supervisor::Docker;
use zirbana_types::{By, Field, Id, Kind, Name, ProcessReference, Refusal, Restart, Row, Start, Subject, grouped};

use crate::parts::{Form, Instance, Placed};
use crate::rules::unhonored_by;
use crate::{Keep, keep, runs, split};

/// An app process of a named environment, its replicas on each machine its place rows name or on its environment's own, kept as an app process is.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    pub keep: Keep,
}

/// Each route of a named environment, those it states and one derived for an app with one process that has a port under an account of one
/// zone, where no stated route answers its zone's apex (decision 176, SHAPE 03.5), beside each address a derived one shares: a derived route
/// answers one address of its backend, as check holds a stated one to (decision 161), so two derived at one address, or one whose zone and
/// subdomain another environment routes, are refused as that address by each environment that routes it.
pub(crate) fn routes(document: &Document, environment: &Environment) -> (Vec<Route>, impl Iterator<Item = Refusal>) {
    let Document { schema: _, backend: _, account, local: _, apps, environments } = document;
    let within = Subject::from(&environment.id);
    let zones = account.iter().flat_map(|account| account.zones.iter().map(|Zone::Cloudflare(zone)| &zone.id)).collect::<Vec<_>>();
    let derive = |of: &Environment| {
        let derived = runs(apps, of).into_iter().filter_map(|app| {
            let ported = app.processes.iter().filter(|(_, process)| process.port.is_some()).collect::<Vec<_>>();
            let ([zone], [(name, _)]) = (&zones, &ported) else { return None };
            Some(Route { zone: (*zone).clone(), target: Target::Process(ProcessReference { app: app.id.clone(), process: (*name).clone() }), subdomain: None, path: None })
        });
        derived.filter(|route| of.routes.iter().all(|stated| Subject::from(stated) != Subject::from(route))).collect::<Vec<_>>()
    };
    let derived = derive(environment);
    let record = |route: &Route| Subject::from(Row::Route { zone: route.zone.clone(), subdomain: route.subdomain.clone(), path: None });
    let others = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| {
        let records = iter::chain(other.routes.iter().map(record), derive(other).iter().map(record)).collect::<BTreeSet<_>>();
        records.into_iter().map(|held| (held, [Subject::from(&other.id)]))
    });
    let addresses = grouped::<_, _, Vec<_>>(derived.iter().map(|route| (record(route), [within.clone()])).chain(others));
    let clashes = addresses.into_iter().filter(move |(_, by)| by.len() > 1 && by.contains(&within));
    let clashes = clashes.filter_map(|(subject, by)| NEBTreeSet::try_from_set(by.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }));
    (environment.routes.iter().cloned().chain(derived).collect(), clashes)
}

/// Each process of the apps an environment runs, the implied `web` of an app of no processes among them (decision 372), on the machines its
/// place rows name or on the one `machine` lands it on, kept as an app process is (DESIGN 08.2 kept thing 06), beside each refusal of it.
///
/// A process one of `routes` reaches on two machines is refused (decision 40). Its `replicas` is a total: each machine takes that total
/// divided by their count, and the first by name one more for the remainder, so fewer replicas than machines are refused, and one that states
/// none runs one on each, so a place row added needs no edit of its app (decision 527 as drafted row [new-3] amends it).
///
/// # Errors
/// A refusal of the implied process's name.
pub(crate) fn processes(
    environment: &Environment,
    here: &[&App],
    routes: &[Route],
    machine: impl Fn(Option<&Id<{ Kind::Machine }>>) -> Result<Id<{ Kind::Machine }>, Option<(Field, By)>>,
) -> Result<(Vec<Run>, Vec<Refusal>), Refusal> {
    let (web, implied) = (Name::try_new("web")?, Process { .. });
    let rows = here.iter().flat_map(|app| {
        let bare = app.processes.is_empty().then_some((&web, &implied));
        iter::chain(bare, &app.processes).map(|(process, stated)| (ProcessReference { app: app.id.clone(), process: process.clone() }, stated))
    });
    let processes = rows.map(|(reference, Process { entry: _, port, replicas, keep: stated })| {
        let keep = keep(stated.clone(), Start::Boot, Restart::Always);
        let placed = environment.place.iter().filter(|row| row.process == reference).map(|row| row.machine.clone()).collect();
        let on = NEBTreeSet::try_from_set(placed).map_or_else(|| machine(None).map(NEBTreeSet::new), Ok);
        let (on, unplaced) = on.map_or_else(|fault| (None, fault), |on| (Some(on), None));
        let scattered = on.as_ref().is_some_and(|on| on.len().get() > 1) && routes.iter().any(|route| matches!(&route.target, Target::Process(target) if *target == reference));
        // A machine past the remainder takes none, refused as fewer, where the replicas stated are fewer than the machines.
        let spread = on.map(|on| {
            let total = replicas.map_or(on.len(), NonZero::from);
            let (each, more) = (total.get() / on.len(), total.get() % on.len());
            let counts = iter::zip(on, 0..).map(|(at, index)| Some((at, NonZero::new(each + usize::from(index < more))?)));
            counts.collect::<Option<BTreeMap<_, _>>>().and_then(NEBTreeMap::try_from_map)
        });
        let fewer = matches!(spread, Some(None)).then_some((Field::Replicas, By::Fewer));
        let faults = unhonored_by(Docker, &keep, *port).chain(scattered.then_some((Field::Place, By::Routed))).chain(unplaced).chain(fewer);
        let subject = Subject::Process(reference.clone());
        let refused = faults.map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect();
        (spread.flatten().map(|counts| Run { process: reference, on: counts, keep }), refused)
    });
    Ok(split(processes))
}

/// The reverse proxy instance of its category's member on each machine a route lands on, its target's, and on no other (decision 529), kept as
/// a part is, which a hosted form keeps behind its vendor's proxied records (decision 530).
pub(crate) fn proxies(routes: &[Route], processes: &[Run], containers: &[Container<Keep, Id<{ Kind::Machine }>>]) -> impl Iterator<Item = Instance<Placed>> {
    let targeted = |target: Target| routes.iter().any(|route| route.target == target);
    let reached = processes.iter().filter(|run| targeted(Target::Process(run.process.clone()))).flat_map(|run| run.on.keys());
    let hosted = containers.iter().filter(|container| targeted(Target::Container(container.id.clone()))).map(|container| &container.on);
    let landed = reached.chain(hosted).cloned().collect::<BTreeSet<_>>();
    let (category, member) = interface(Category::ReverseProxy).instance;
    landed.into_iter().map(move |on| {
        let form = Form::Machine { member, on, keep: keep(zirbana_types::Keep::default(), Start::Boot, Restart::Always) };
        Instance { category, shares: Vec::new(), placed: Placed { id: None, form } }
    })
}
