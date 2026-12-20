use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEBTreeMap, NEVec};
use zirbana_document::host::Supervisor::Docker;
use zirbana_document::application::{App, Once, Process, Steady};
use zirbana_document::environment::{Environment, Place};
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::identity::{Id, Kind, ProcessReference, Thing};
use zirbana_document::measure::Size;
use zirbana_document::process::{Keep, Restart, Start};

use crate::keep::supervised;
use crate::placement::{Candidates, landing};
use crate::resources::split;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run<Assignment = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub process: ProcessReference,
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub once: Once,
    pub on: Assignment,
    pub keep: Keep<Start, Restart, NonZero<u16>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn processes(environment: &Environment, placements: &BTreeMap<&Thing, Vec<&Place>>, here: &[&App]) -> (Vec<Run<Candidates>>, Vec<Refusal>) {
    let rows = here.iter().flat_map(|app| {
        app.processes().map(|(process, stated)| (ProcessReference { app: app.id.clone(), process: process.clone() }, stated))
    });
    let within = Subject::from(&environment.id);
    split(rows.map(|(reference, Process { entry, port, memory, cpus, gpus, once, keep: Steady { ready, stop } })| {
        let task = once.is_task();
        let (start, restart) = match task {
            true => (Start::Manual, Restart::Never),
            false => (Start::Boot, Restart::Always),
        };
        let (keep, faults) = supervised(Docker, Keep { start, restart, ready: ready.clone(), stop: *stop, .. }, *port);
        let subject = Subject::Process(reference.clone());
        let unhonored = |field, by| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() };
        let landed = landing(environment, placements.get(&Thing::Process(reference.clone())).and_then(|rows| rows.first().copied()), unhonored).and_then(|placement| match (task, placement.count()) {
            (true, 2..) => Err(unhonored(Field::Replicas, By::Copies)),
            _ => Ok(placement),
        });
        let (on, unplaced) = landed.map_or_else(|refused| (None, Some(refused)), |on| (Some(on), None));
        let refused = faults.map(|(field, by)| unhonored(field, by)).chain(unplaced).collect();
        (on.zip(keep).map(|(on, keep)| Run { process: reference, entry: entry.clone(), port: *port, memory: *memory, cpus: *cpus, gpus: *gpus, once: once.clone(), on, keep }), refused)
    }))
}
