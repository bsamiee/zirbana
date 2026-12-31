use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::monitoring::{Indicator, Objective};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::ObservationStore;

use crate::observation::collection;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Turn {
    Judging,
    Probing,
}

pub(super) struct Roles<'named> {
    named: &'named Environment,
    stores: Vec<&'named ObservationStore>,
    pub(super) judges: Vec<&'named Id<{ Kind::Machine }>>,
    pub(super) probers: Vec<&'named Id<{ Kind::Machine }>>,
    entrances: Vec<&'named Id<{ Kind::Machine }>>,
}

impl<'named> Roles<'named> {
    pub(super) fn new(named: &'named Environment, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> Self {
        let machines = || named.hosts().map(|machine| &machine.id);
        let stores = collection::stores(named).collect::<Vec<_>>();
        let judges = if stores.is_empty() { machines().min().into_iter().collect() } else { stores.iter().map(|store| &store.on).collect::<Vec<_>>() };
        let is_outside = |machine: &&Id<{ Kind::Machine }>| !entrances.contains(*machine);
        let chosen = named.monitoring.as_ref().and_then(|monitoring| monitoring.probe_from.as_ref()).filter(is_outside);
        let elsewhere = || machines().filter(is_outside).min().filter(|_| !judges.iter().any(is_outside));
        let (outside, inside): (Vec<_>, Vec<_>) = judges.iter().copied().partition(is_outside);
        let in_turn = chosen.or_else(elsewhere).into_iter().chain(outside).chain(inside).unique();
        let probers = in_turn.take(if stores.is_empty() { 1 } else { usize::MAX }).collect();
        Self { named, stores, judges, probers, entrances: machines().filter(|machine| entrances.contains(*machine)).collect() }
    }

    pub(super) fn turns(&self, machine: &Id<{ Kind::Machine }>) -> BTreeMap<Turn, Vec<Name>> {
        let judges_itself = self.stores.is_empty() && (self.named.is_observed() || self.judges.contains(&machine) || self.probes(machine));
        let ahead = |order: &[&Id<{ Kind::Machine }>]| {
            let position = order.iter().position(|candidate| *candidate == machine)?;
            Some(order.iter().take(position).map(|candidate| candidate.name().clone()).collect())
        };
        let judging = if judges_itself { Some(Vec::new()) } else { ahead(&self.judges) };
        [(Turn::Judging, judging), (Turn::Probing, ahead(&self.probers))].into_iter().filter_map(|(turn, ahead)| Some((turn, ahead?))).collect()
    }

    pub(super) fn probes(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.probers.contains(&machine) || self.named.objectives.iter().any(|objective| objective.of.pinned() == Some(machine)) }

    pub(super) fn performers<'roles>(&'roles self, objective: &'roles Objective) -> Vec<&'roles Id<{ Kind::Machine }>> {
        match &objective.of {
            Indicator::Probe { on: Some(machine), .. } => vec![machine],
            Indicator::Probe { on: None, .. } => self.probers.clone(),
            Indicator::Requests { .. } if self.stores.is_empty() => self.entrances.clone(),
            Indicator::Requests { .. } => self.judges.clone(),
        }
    }

    pub(super) fn is_store(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.stores.iter().any(|store| store.on == *machine) }
}
