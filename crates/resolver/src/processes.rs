//! Each process of a named environment's apps on the machines it runs on, each route of that environment, stated or derived, and the reverse
//! proxy on each machine a route lands on.

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::{NEBTreeMap, NEBTreeSet};
use zirbana_catalog::Category;
use zirbana_document::{App, Container, Document, Environment, Process, Route, Target, answered};
use zirbana_types::Supervisor::Docker;
use zirbana_types::{Id, Kind, Name, ProcessReference, Refusal, Restart, Row, Start, Subject, Thing, grouped};

use crate::parts::{Form, Instance, Placed};
use crate::rules::unhonored_by;
use crate::{Keep, keep, landing, row, runs, serving, split};

/// An app process of a named environment, its replicas on each machine its place row names or on its environment's one, kept as an app process is.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    pub keep: Keep,
}

/// Each route of a named environment, those it states and one derived for an app with one process that has a port under its environment's own
/// zone, where no stated route answers its name under any path (decisions 176 and 627), beside each name its routes share with a derived one: a
/// derived route answers one name of its backend, as check holds a stated one to (decision 161), so two derived at one name, or a name one
/// environment derives and another routes, are refused as that name by each environment that routes it, its `label` before it (decision 625).
pub(crate) fn routes(document: &Document, environment: &Environment) -> (Vec<Route>, impl Iterator<Item = Refusal>) {
    let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments } = document;
    let within = Subject::from(&environment.id);
    // The name a route of `of` answers across environments: its zone and labels, whatever its path (decision 161).
    let record = |of: &Environment, route: &Route| answered(of, route).map(|name| name.map(|(zone, subdomain)| Subject::from(Row::Route { zone, subdomain, path: None })));
    let derive = |of: &Environment| {
        let derived = runs(apps, of).into_iter().filter(|_| of.zone.is_some()).filter_map(|app| {
            let mut ported = app.processes.iter().filter(|(_, process)| process.port.is_some());
            let (Some((name, _)), None) = (ported.next(), ported.next()) else { return None };
            Some(Route { target: Target::Process(ProcessReference { app: app.id.clone(), process: name.clone() }), subdomain: None, path: None, timeout: None, zone: None })
        });
        derived.filter(|route| of.routes.iter().all(|stated| record(of, stated) != record(of, route))).collect::<Vec<_>>()
    };
    let derived = derive(environment);
    // A name check refused never reaches here, and each that did is kept as its refusal.
    let named = |of: &Environment, routes: &[&Route]| routes.iter().map(|route| record(of, route)).filter_map(Result::transpose).collect::<Vec<_>>();
    // The names of routes, each a name check refused beside them as its refusal.
    let split_named = |of: &Environment, routes: &[&Route]| split(named(of, routes).into_iter().map(|name| name.map_or_else(|refused| (None, vec![refused]), |name| (Some(name), Vec::new()))));
    let others = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| {
        // Each name check refused in another environment is that environment's refusal, which its own placement reports.
        let records = split_named(other, &iter::chain(&other.routes, &derive(other)).collect::<Vec<_>>()).0.into_iter().collect::<BTreeSet<_>>();
        records.into_iter().map(|held| (held, [Subject::from(&other.id)]))
    });
    // A writer's routes count once per name, however many paths they state, and each derived route once of its own.
    let ((stated, unstated), (derived_names, underived)) = (split_named(environment, &environment.routes.iter().collect::<Vec<_>>()), split_named(environment, &derived.iter().collect::<Vec<_>>()));
    let unnamed = iter::chain(unstated, underived);
    #[expect(clippy::needless_collect, reason = "the set holds one name for each a writer routes under several paths, which a list would count twice")]
    let held = iter::chain(stated.into_iter().collect::<BTreeSet<_>>(), derived_names).map(|held| (held, [within.clone()]));
    let addresses = grouped::<_, _, Vec<_>>(held.chain(others));
    let clashes = addresses.into_iter().filter(move |(_, by)| by.len() > 1 && by.contains(&within));
    let clashes = clashes.filter_map(|(subject, by)| NEBTreeSet::try_from_set(by.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }));
    (environment.routes.iter().cloned().chain(derived).collect(), clashes.chain(unnamed))
}

/// Each process of the apps an environment runs, the implied `web` of an app of no processes among them (decision 372), on the machines its place
/// row names or on the one machine of its environment, kept as an app process is (DESIGN 08.2 kept thing 06), restarting whenever it exits
/// (decision 629), beside each refusal of it.
///
/// Its `replicas` is a total: each machine its row counts takes that total divided by their count, and the first by name one more for the
/// remainder, so a total below the machines runs one on each of the first, and one that states none runs one on each, so a machine row added needs
/// no edit (decisions 623 and 630).
///
/// # Errors
/// A refusal of the implied process's name.
pub(crate) fn processes(environment: &Environment, here: &[&App]) -> Result<(Vec<Run>, Vec<Refusal>), Refusal> {
    let (web, implied) = (Name::try_new("web")?, Process { .. });
    let rows = here.iter().flat_map(|app| {
        let bare = app.processes.is_empty().then_some((&web, &implied));
        iter::chain(bare, &app.processes).map(|(process, stated)| (ProcessReference { app: app.id.clone(), process: process.clone() }, stated))
    });
    let processes = rows.map(|(reference, Process { entry: _, port, once: _, gpus: _, memory: _, cpus: _, keep: stated })| {
        let keep = Keep { start: Start::Boot, restart: Restart::Always, ready: stated.ready.clone(), stop: stated.stop, .. };
        let thing = Thing::Process(reference.clone());
        let (on, unplaced) = landing(environment, row(environment, |placed| *placed == thing)).map_or_else(|fault| (None, fault), |on| (Some(on), None));
        let spread = on.and_then(|(on, replicas)| {
            let on = on.into_iter().collect::<BTreeSet<_>>();
            let total = replicas.map_or(on.len(), |replicas| NonZero::<usize>::from(replicas).get());
            let (each, more) = (total / on.len(), total % on.len());
            let counts = on.into_iter().enumerate().filter_map(|(index, at)| NonZero::new(each + usize::from(index < more)).map(|count| (at, count)));
            NEBTreeMap::try_from_map(counts.collect::<BTreeMap<_, _>>())
        });
        let subject = Subject::Process(reference.clone());
        let refused = unhonored_by(Docker, &keep, *port).chain(unplaced).map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect();
        (spread.map(|counts| Run { process: reference, on: counts, keep }), refused)
    });
    Ok(split(processes))
}

/// The reverse proxy instance of the member that serves its category on each machine a route lands on, its target's, and on no other (decision
/// 529), kept as a part is, which a hosted form keeps behind its vendor's proxied records (decision 530).
pub(crate) fn proxies(environment: &Environment, routes: &[Route], processes: &[Run], containers: &[Container<Keep, Id<{ Kind::Machine }>>]) -> impl Iterator<Item = Instance<Placed>> {
    let reached = processes.iter().filter(|run| routes.iter().any(|route| matches!(&route.target, Target::Process(target) if *target == run.process)));
    let hosted = containers.iter().filter(|container| routes.iter().any(|route| matches!(&route.target, Target::Container(target) if *target == container.id)));
    let landed = reached.flat_map(|run| run.on.keys()).chain(hosted.map(|container| &container.on)).cloned().collect::<BTreeSet<_>>();
    let (category, member) = serving(&environment.members, Category::ReverseProxy);
    landed.into_iter().map(move |on| {
        let form = Form::Machine { member, on, keep: keep(zirbana_types::Keep::default(), Start::Boot, Restart::Always) };
        Instance { category, shares: Vec::new(), placed: Placed { id: None, form } }
    })
}
