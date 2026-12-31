use core::time::Duration;
use std::collections::BTreeSet;

use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::monitoring::{Indicator, Objective};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::Scrape;

use super::Route;
use crate::observation::{collection, freshness};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Measurements {
    pub(super) hosts: BTreeSet<Name>,
    pub(super) scrapes: BTreeSet<String>,
}

#[derive(Debug, Serialize, Deserialize, derive_more::Display, strum::EnumTryAs)]
pub(super) enum Task {
    #[display("evaluation")]
    Evaluation(Measurements),
    #[display("routes")]
    Routes(Vec<Route>),
    #[display("objectives/{}", _0.name)]
    Objective(Box<Objective>),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Work {
    pub(super) task: Task,
    pub(super) within: Duration,
    pub(super) performers: Vec<Name>,
}

pub(crate) struct Roles<'named> {
    named: &'named Environment,
    stores: Vec<&'named Id<{ Kind::Machine }>>,
    probers: Vec<&'named Id<{ Kind::Machine }>>,
    entrances: Vec<&'named Id<{ Kind::Machine }>>,
}

impl<'named> Roles<'named> {
    pub(crate) fn new(named: &'named Environment, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> Self {
        let machines = || named.hosts().map(|machine| &machine.id);
        let stores = collection::stores(named).map(|store| &store.on).collect_vec();
        let judges = if stores.is_empty() { machines().min().into_iter().collect() } else { stores.clone() };
        let is_outside = |machine: &&Id<{ Kind::Machine }>| !entrances.contains(*machine);
        let chosen = named.monitoring.as_ref().and_then(|monitoring| monitoring.probe_from.as_ref()).filter(is_outside);
        let elsewhere = || machines().filter(is_outside).min().filter(|_| !judges.iter().any(is_outside));
        let in_turn = chosen.or_else(elsewhere).into_iter().chain(judges.iter().copied().sorted_by_key(|machine| entrances.contains(*machine))).unique();
        let probers = in_turn.take(if stores.is_empty() { 1 } else { usize::MAX }).collect();
        Self { named, stores, probers, entrances: machines().filter(|machine| entrances.contains(*machine)).collect() }
    }

    // --- [MACHINES]

    pub(crate) fn is_needed(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let probes = |objective: &Objective| objective.of.pinned().map_or_else(|| self.probers.contains(&machine), |on| on == machine);
        self.named.is_observed() || self.named.objectives.iter().any(probes)
    }

    pub(crate) fn judges(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.stores.is_empty() || self.stores.contains(&machine) }

    pub(in crate::observation) fn scrapes(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        self.stores.contains(&machine) || self.stores.is_empty() && self.named.hosts().next().is_some_and(|first| first.id == *machine)
    }

    // --- [WORKS]

    pub(super) fn works(&self, machine: &Id<{ Kind::Machine }>, routes: Vec<Route>) -> Vec<Work> {
        let Self { named, stores, probers, entrances } = self;
        let (period, is_store) = (collection::period(named), stores.contains(&machine));
        let judges = if stores.is_empty() { vec![machine] } else { stores.clone() };
        let evaluation = named.is_observed().then(|| {
            let hosts = named.hosts().map(|host| &host.id).filter(|host| is_store || *host == machine).map(|host| host.name().clone()).collect();
            let scrapes = named.prometheus.iter().filter(|_| self.scrapes(machine)).map(Scrape::identity).collect();
            (Task::Evaluation(Measurements { hosts, scrapes }), judges.clone(), period.saturating_mul(2))
        });
        let routes = Some(routes).filter(|routes| !routes.is_empty()).map(|routes| (Task::Routes(routes), probers.clone(), period.saturating_mul(2)));
        let objectives = named.objectives.iter().map(|objective| {
            let (performers, cadence, answer): (Vec<_>, Duration, Duration) = match &objective.of {
                Indicator::Probe { on, every, timeout, .. } => (on.as_ref().map_or_else(|| probers.clone(), |on| vec![on]), (*every).into(), timeout.unwrap_or(*every).into()),
                Indicator::Requests { .. } => (judges.iter().copied().filter(|judge| is_store || entrances.contains(judge)).collect(), period, period),
            };
            (Task::Objective(Box::new(objective.clone())), performers, cadence.saturating_mul(2).saturating_add(answer))
        });
        let known = chain!(evaluation, routes, objectives).filter(|(_, performers, _)| is_store || performers.contains(&machine));
        let works = known.map(|(task, performers, within)| {
            let is_replaced_at_once = performers.contains(&machine) && performers.iter().all(|performer| *performer == machine || stores.contains(performer));
            let within = if is_replaced_at_once { within } else { within.max(freshness(period).saturating_add(period)) };
            Work { task, within, performers: performers.into_iter().map(|performer| performer.name().clone()).collect() }
        });
        works.collect()
    }
}
