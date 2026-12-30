use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::monitoring::{Indicator, Objective};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::telemetry::ObservationStore;

use crate::changes::machine_address;
use crate::observation::collection;
use crate::state::Snapshot;
use crate::state::work::Resource;
use crate::state::work::duties::{Assignment, Duty, MonitorSettings};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Roles<'named> {
    named: &'named Environment,
    stores: Vec<&'named ObservationStore>,
    pub(super) judges: Vec<&'named Id<{ Kind::Machine }>>,
    pub(super) probers: Vec<&'named Id<{ Kind::Machine }>>,
    entrances: Vec<&'named Id<{ Kind::Machine }>>,
}

impl<'named> Roles<'named> {
    pub(super) fn new(named: &'named Environment, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> Self {
        let judges = judges(named);
        let is_outside = |machine: &&Id<{ Kind::Machine }>| !entrances.contains(*machine);
        let chosen = named.monitoring.as_ref().and_then(|held| held.probe_from.as_ref()).filter(is_outside);
        let elsewhere = || machines(named).filter(is_outside).min().filter(|_| !judges.iter().any(is_outside));
        let stores = collection::stores(named).collect::<Vec<_>>();
        let (outside, inside): (Vec<_>, Vec<_>) = judges.iter().copied().partition(is_outside);
        let in_turn = chosen.or_else(elsewhere).into_iter().chain(outside).chain(inside).unique();
        let probers = in_turn.take(if stores.is_empty() { 1 } else { usize::MAX }).collect();
        Self { named, stores, judges, probers, entrances: machines(named).filter(|machine| entrances.contains(*machine)).collect() }
    }

    pub(super) fn judging(&self, machine: &Id<{ Kind::Machine }>) -> Option<Vec<Name>> {
        let judges_itself = self.stores.is_empty() && (self.named.is_observed() || self.judges.contains(&machine) || self.probes(machine));
        if judges_itself { Some(Vec::new()) } else { turn(&self.judges, machine) }
    }

    pub(super) fn probing(&self, machine: &Id<{ Kind::Machine }>) -> Option<Vec<Name>> { turn(&self.probers, machine) }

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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn turn(order: &[&Id<{ Kind::Machine }>], machine: &Id<{ Kind::Machine }>) -> Option<Vec<Name>> {
    let ahead = order.iter().take_while(|candidate| **candidate != machine).map(|candidate| candidate.name().clone());
    order.contains(&machine).then(|| ahead.collect())
}

pub(crate) fn machines(named: &Environment) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { named.hosts().map(|machine| &machine.id) }

pub(super) fn installed<'known>(named: &'known Environment, state: &'known Snapshot) -> impl Iterator<Item = (&'known Id<{ Kind::Machine }>, &'known MonitorSettings)> {
    machines(named).filter_map(move |id| {
        let record = state.record(&machine_address(id.name(), Some(HostDuty::Monitor.into())))?;
        let Duty { assignment: Assignment::Monitor(settings), .. } = Duty::work(&record.current.as_ref()?.work)? else { return None };
        Some((id, settings.as_ref()))
    })
}

pub(super) fn installed_stores<'known>(named: &'known Environment, state: &'known Snapshot) -> Vec<&'known Id<{ Kind::Machine }>> {
    let stores = installed(named, state).filter_map(|(id, settings)| {
        let position = settings.collecting.as_ref()?.collection.stores.iter().position(|store| store.on == *id)?;
        Some((position, id))
    });
    stores.sorted().map(|(_, id)| id).collect()
}

pub(super) fn installed_judges<'known>(named: &'known Environment, state: &'known Snapshot) -> Vec<&'known Id<{ Kind::Machine }>> {
    let stores = installed_stores(named, state);
    if stores.is_empty() { installed(named, state).filter(|(_, settings)| settings.alerting.is_some()).map(|(id, _)| id).min().into_iter().collect() } else { stores }
}

pub(super) fn judges(named: &Environment) -> Vec<&Id<{ Kind::Machine }>> {
    let stores = collection::stores(named).map(|store| &store.on).collect::<Vec<_>>();
    if stores.is_empty() { machines(named).min().into_iter().collect() } else { stores }
}
