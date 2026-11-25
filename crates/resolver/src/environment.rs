//! A named environment placed: the form each category takes, the machine each thing lands on, and each route, beside every refusal of them.

use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use zirbana_catalog::Category;
use zirbana_document::{Document, Environment, Route, Scheduling, Scope};
use zirbana_types::Supervisor::Systemd;
use zirbana_types::{By, Field, Id, Kind, Refusal, Subject};

use crate::parts::{Form, Placed, collided, instances, requested};
use crate::processes::{Run, processes, proxies};
use crate::rules::kept;
use crate::{Resources, membered, offered, runs};

/// What a named environment runs, and where: its resources on its machines, each process of its apps, and each route, stated or derived.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub resources: Resources<Id<{ Kind::Machine }>, Placed>,
    pub processes: Vec<Run>,
    pub routes: Vec<Route>,
}

/// Resolves one named environment of a document, and every refusal of it joined.
///
/// It gives the form each category takes, the machine each thing lands on, each default its writer leaves to what a thing is and where it runs,
/// each route derived, and a reverse proxy instance on each machine a route lands on (decision 529), refusing two holders of one host port on
/// one machine (decision 528). A stated `'cluster'` is refused until the cluster step (decision 156), beside the rules that read no cluster:
/// `servers` it leaves out over several machines (decision 165), two forms or members of one category (decision 164), its requests, and its
/// daemons, which stay units of systemd under a cluster (decision 37).
pub fn placed(document: &Document, environment: &Environment) -> Result<Placement, NEVec<Refusal>> {
    let within = Subject::from(&environment.id);
    let (several, cluster) = (environment.machines.len() > 1, environment.scheduling == Some(Scheduling::Cluster));
    // Two forms or two members of one category, one refusal per field, however many repeat (decision 164).
    let twice = |mut categories: &mut dyn Iterator<Item = Category>| {
        let mut seen = BTreeSet::new();
        !Iterator::all(&mut categories, |category| seen.insert(category))
    };
    let rules = [
        (cluster && several && environment.servers.is_none(), Field::Servers, By::Several),
        (!cluster && several && environment.on.is_none(), Field::On, By::Several),
        (twice(&mut environment.forms.iter().copied().map(offered)), Field::Forms, By::Twice),
        (twice(&mut environment.members.iter().map(|stated| membered(*stated).0)), Field::Members, By::Twice),
    ];
    let broken = rules.into_iter().filter(|(broken, _, _)| *broken).map(|(_, field, by)| Refusal::Unhonored { subject: within.clone(), field, by });
    let here = runs(&document.apps, environment);
    let (shares, requested) = requested(here.iter().copied());
    // Nothing lands under a cluster before the cluster step, and the rules that read where a thing lands wait for it.
    if cluster {
        let (_, _, daemons) = kept(&[], &environment.daemons, Systemd, Scope::System, |on| Ok(on.cloned()));
        return Err(NEVec::from((Refusal::Unhonored { subject: within.clone(), field: Field::Scheduling, by: By::Cluster }, broken.chain(requested).chain(daemons).collect())));
    }
    // The machine a thing lands on: its own, its environment's, or its environment's one, refused by name where it holds none and by its
    // environment alone where it holds several and names none of them (decisions 163 and 166).
    let implied = match (&environment.on, &environment.machines) {
        (Some(on), _) => Some(on),
        (None, [one]) => Some(&one.id),
        (None, _) => None,
    };
    let machine = |stated: Option<&Id<{ Kind::Machine }>>| stated.or(implied).cloned().ok_or_else(|| (!several).then_some((Field::Machines, By::NoMachine)));
    let (containers, daemons, kept) = kept(&environment.containers, &environment.daemons, Systemd, Scope::System, machine);
    let (instances, placing) = instances(document, environment, &here, shares, machine);
    let (processes, routes, running) = processes(document, environment, &here, machine).map_err(|refusal| nev![refusal])?;
    // Parts and processes on two machines reach each other over the account's private network, refused with none (decision 44).
    let parts = instances.iter().filter_map(|instance| match &instance.placed.form {
        Form::Machine { member: _, on, keep: _ } => Some(on),
        Form::Vendor(_) => None,
    });
    let machines = parts.chain(processes.iter().flat_map(|run| run.on.keys())).collect::<BTreeSet<_>>();
    let unjoined = machines.len() > 1 && document.account.as_ref().is_none_or(|account| account.network.is_none());
    let unjoined = unjoined.then(|| Refusal::Unhonored { subject: within.clone(), field: Field::Machines, by: By::NoNetwork });
    let collided = collided(&instances, &processes, &here);
    let refused = broken.chain(kept).chain(requested).chain(placing).chain(running).chain(unjoined).chain(collided).collect();
    let instances = iter::chain(instances, proxies(&routes, &processes, &containers)).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Placement { resources: Resources { containers, daemons, instances }, processes, routes }), Err)
}
