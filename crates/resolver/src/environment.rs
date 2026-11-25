//! A named environment placed: the form each category takes, the machine each thing lands on, and each route, beside every refusal of them.

use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use zirbana_document::{Document, Environment, Route, Scheduling, Scope, offered};
use zirbana_types::Supervisor::Systemd;
use zirbana_types::{By, Field, Id, Kind, Refusal, Subject, Thing};

use crate::parts::{Placed, collided, instances, requested};
use crate::processes::{Run, processes, proxies, routes};
use crate::rules::kept;
use crate::{Resources, landed_on, membered, row, runs};

/// What a named environment runs, and where: its resources on its machines, each process of its apps, and each route, stated or derived.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Placed>,
    pub processes: Vec<Run>,
    pub routes: Vec<Route>,
}

/// Resolves one named environment of a document, and every refusal of it joined.
///
/// It gives the form each category takes, the machine each thing lands on by its place row (decision 623), each default its writer leaves to what a
/// thing is and where it runs, each route derived, and a reverse proxy instance on each machine a route lands on (decision 529), refusing two holders
/// of one host port on one machine (decision 528). A stated `'cluster'` is refused until the cluster step (decision 156), beside the rules that read
/// no cluster: two forms or members of one category (decision 164), its requests, and its daemons, which stay units of systemd under a cluster
/// (decision 37).
pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    let within = Subject::from(&environment.id);
    let cluster = environment.scheduling == Some(Scheduling::Cluster);
    // Two forms or two members of one category, where their categories are fewer than they are, one refusal per field (decision 164).
    let rules = [
        (environment.forms.iter().map(|form| offered(*form)).collect::<BTreeSet<_>>().len() < environment.forms.len(), Field::Forms, By::Twice),
        (environment.members.iter().map(|stated| membered(*stated).0).collect::<BTreeSet<_>>().len() < environment.members.len(), Field::Members, By::Twice),
    ];
    let broken = rules.into_iter().filter(|(broken, _, _)| *broken).map(|(_, field, by)| Refusal::Unhonored { subject: within.clone(), field, by });
    let here = runs(&document.apps, environment);
    let (shares, requested) = requested(here.iter().copied());
    // Nothing lands under a cluster before the cluster step, and the rules that read where a thing lands wait for it.
    if cluster {
        let (_, _, daemons) = kept(&[], &environment.daemons, Systemd, Scope::System, |_| Ok(()));
        return Err(NEVec::from((Refusal::Unhonored { subject: within.clone(), field: Field::Scheduling, by: By::Cluster }, broken.chain(requested).chain(daemons).collect())));
    }
    // The machine a container or a daemon lands on, by the place row of its thing.
    let machine = |thing: &Thing| landed_on(environment, row(environment, |placed| placed == thing));
    let (containers, daemons, kept) = kept(&environment.containers, &environment.daemons, Systemd, Scope::System, machine);
    let (instances, placing) = instances(document, environment, &here, shares);
    let (routes, clashes) = routes(document, environment);
    let (processes, running) = processes(environment, &here).map_err(|refusal| nev![refusal])?;
    let collided = collided(&instances, &processes, &here);
    let refused = broken.chain(kept).chain(requested).chain(placing).chain(clashes).chain(running).chain(collided).collect();
    let instances = iter::chain(instances, proxies(environment, &routes, &processes, &containers)).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
}
