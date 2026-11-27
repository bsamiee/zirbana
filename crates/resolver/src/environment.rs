use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use zirbana_document::{Document, Environment, Route, Scheduling};
use zirbana_types::Supervisor::Systemd;
use zirbana_types::{By, Field, Id, Kind, Refusal, Scope, Subject, Thing};

use crate::parts::{Placed, collided, instances, requested};
use crate::processes::{Run, processes, proxies, routes};
use crate::rules::kept;
use crate::{Resources, landed_on, membered, row, runs};

#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Placed>,
    pub processes: Vec<Run>,
    pub routes: Vec<Route>,
}

pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    let within = Subject::from(&environment.id);
    let cluster = environment.scheduling == Scheduling::Cluster;
    let rules = [
        (environment.forms.iter().map(|form| zirbana_providers::category(*form)).collect::<BTreeSet<_>>().len() < environment.forms.len(), Field::Forms, By::Twice),
        (environment.members.iter().map(|stated| membered(*stated).0).collect::<BTreeSet<_>>().len() < environment.members.len(), Field::Members, By::Twice),
    ];
    let broken = rules.into_iter().filter(|(broken, _, _)| *broken).map(|(_, field, by)| Refusal::Unhonored { subject: within.clone(), field, by });
    let here = runs(&document.apps, environment);
    let (shares, requested) = requested(here.iter().copied());
    if cluster {
        let (_, _, daemons) = kept(&[], &environment.daemons, Systemd, Scope::System, |_| Ok(()));
        return Err(NEVec::from((Refusal::Unhonored { subject: within.clone(), field: Field::Scheduling, by: By::Cluster }, broken.chain(requested).chain(daemons).collect())));
    }
    let machine = |thing: &Thing| landed_on(environment, row(environment, |placed| placed == thing));
    let (containers, daemons, kept) = kept(&environment.containers, &environment.daemons, Systemd, Scope::System, machine);
    let (instances, placing) = instances(document, environment, shares);
    let (routes, clashes) = routes(document, environment);
    let (processes, running) = processes(environment, &here).map_err(|refusal| nev![refusal])?;
    let collided = collided(&instances, &processes);
    let refused = broken.chain(kept).chain(requested).chain(placing).chain(clashes).chain(running).chain(collided).collect();
    let instances = iter::chain(instances, proxies(environment, &routes, &processes, &containers)).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
}
