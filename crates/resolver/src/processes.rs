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

#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    pub keep: Keep,
}

pub(crate) fn routes(document: &Document, environment: &Environment) -> (Vec<Route>, impl Iterator<Item = Refusal>) {
    let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments } = document;
    let within = Subject::from(&environment.id);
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
    let named = |of: &Environment, routes: &[&Route]| routes.iter().map(|route| record(of, route)).filter_map(Result::transpose).collect::<Vec<_>>();
    let split_named = |of: &Environment, routes: &[&Route]| split(named(of, routes).into_iter().map(|name| name.map_or_else(|refused| (None, vec![refused]), |name| (Some(name), Vec::new()))));
    let others = environments.iter().filter(|other| other.id != environment.id).flat_map(|other| {
        let records = split_named(other, &iter::chain(&other.routes, &derive(other)).collect::<Vec<_>>()).0.into_iter().collect::<BTreeSet<_>>();
        records.into_iter().map(|held| (held, [Subject::from(&other.id)]))
    });
    let ((stated, unstated), (derived_names, underived)) = (split_named(environment, &environment.routes.iter().collect::<Vec<_>>()), split_named(environment, &derived.iter().collect::<Vec<_>>()));
    let unnamed = iter::chain(unstated, underived);
    #[expect(clippy::needless_collect, reason = "the set holds one name for each a writer routes under several paths, which a list would count twice")]
    let held = iter::chain(stated.into_iter().collect::<BTreeSet<_>>(), derived_names).map(|held| (held, [within.clone()]));
    let addresses = grouped::<_, _, Vec<_>>(held.chain(others));
    let clashes = addresses.into_iter().filter(move |(_, by)| by.len() > 1 && by.contains(&within));
    let clashes = clashes.filter_map(|(subject, by)| NEBTreeSet::try_from_set(by.into_iter().collect()).map(|by| Refusal::Duplicate { subject, by }));
    (environment.routes.iter().cloned().chain(derived).collect(), clashes.chain(unnamed))
}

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
