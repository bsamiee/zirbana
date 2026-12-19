use core::num::NonZero;

use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use zirbana_document::Supervisor::Docker;
use zirbana_document::{App, Environment, Id, Keep, Kind, Process, ProcessReference, Refusal, Restart, Size, Start, Steady, Subject, Thing};

use crate::keep::supervised;
use crate::placement::{MachinePlace, landing, row};
use crate::resolution::split;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    pub keep: Keep<Start, Restart, NonZero<u16>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn processes(environment: &Environment, here: &[&App]) -> (Vec<Run>, Vec<Refusal>) {
    let rows = here.iter().flat_map(|app| {
        let declared = zirbana_document::processes(app);
        declared.map(|(process, stated)| (ProcessReference { app: app.id.clone(), process: process.into_owned() }, stated))
    });
    let within = Subject::from(&environment.id);
    split(rows.map(|(reference, Process { entry, port, memory, cpus, gpus, once, keep: Steady { ready, stop } })| {
        let (start, restart) = if *once { (Start::Manual, Restart::Never) } else { (Start::Boot, Restart::Always) };
        let (keep, faults) = supervised(Docker, Keep { start, restart, ready: ready.clone(), stop: *stop, .. }, *port);
        let subject = Subject::Process(reference.clone());
        let unhonored = |field, by| Refusal::Unhonored { subject: subject.clone().into(), field, by, within: within.clone().into() };
        let place = row(environment, &Thing::Process(reference.clone())).unwrap_or(MachinePlace { on: None, replicas: Some(NonZero::<u16>::MIN) });
        let landed = landing(environment, Some(place), unhonored);
        let (on, unplaced) = landed.map_or_else(|refused| (None, Some(refused)), |on| (Some(on), None));
        let spread = on.and_then(|MachinePlace { on: machines, replicas }| {
            let over = machines.into_nonempty_iter().collect::<NEBTreeSet<_>>();
            let total = replicas.map_or(over.len(), NonZero::<usize>::from).get();
            let (each, more) = (total / over.len(), total % over.len());
            let counts = over.into_iter().enumerate().filter_map(|(index, at)| Some((at, NonZero::new(each + usize::from(index < more))?)));
            NEBTreeMap::try_from_map(counts.collect())
        });
        let refused = faults.map(|(field, by)| unhonored(field, by)).chain(unplaced).collect();
        (spread.zip(keep).map(|(counts, keep)| Run { process: reference, entry: entry.clone(), port: *port, memory: *memory, cpus: *cpus, gpus: *gpus, on: counts, keep }), refused)
    }))
}
