use core::iter;
use core::num::NonZero;

use nonempty_collections::{IntoNonEmptyIterator as _, NEBTreeMap, NEBTreeSet, NonEmptyIterator as _};
use zirbana_document::{App, Environment, Process, Steady};
use zirbana_types::Supervisor::Docker;
use zirbana_types::{Command, Id, Kind, Name, ProcessReference, Refusal, Restart, Size, Start, Subject, Thing};

use crate::keep::unhonored_by;
use crate::placement::{landing, row};
use crate::{Keep, split};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub process: ProcessReference,
    pub entry: Option<Command>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub on: NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>,
    pub keep: Keep,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn processes(environment: &Environment, here: &[&App]) -> (Vec<Run>, Vec<Refusal>) {
    #[expect(clippy::expect_used, reason = "`web` is one label of lowercase letters, which `Name` admits")]
    let web = Name::try_new("web").expect("a name");
    let implied = Process { .. };
    let rows = here.iter().flat_map(|app| {
        let bare = app.processes.is_empty().then_some((&web, &implied));
        iter::chain(bare, &app.processes).map(|(process, stated)| (ProcessReference { app: app.id.clone(), process: process.clone() }, stated))
    });
    split(rows.map(|(reference, Process { entry, port, memory, cpus, gpus, once, keep: Steady { ready, stop } })| {
        let (start, restart) = if *once { (Start::Manual, Restart::Never) } else { (Start::Boot, Restart::Always) };
        let keep = Keep { start, restart, ready: ready.clone(), stop: *stop, .. };
        let thing = Thing::Process(reference.clone());
        let (on, unplaced) = landing(environment, row(environment, |placed| *placed == thing)).map_or_else(|fault| (None, fault), |on| (Some(on), None));
        let spread = on.and_then(|(machines, replicas)| {
            let over = machines.into_nonempty_iter().collect::<NEBTreeSet<_>>();
            let total = replicas.map_or(over.len(), NonZero::<usize>::from).get();
            let (each, more) = (total / over.len(), total % over.len());
            let counts = over.into_iter().enumerate().filter_map(|(index, at)| NonZero::new(each + usize::from(index < more)).map(|count| (at, count)));
            NEBTreeMap::try_from_map(counts.collect())
        });
        let subject = Subject::Process(reference.clone());
        let refused = unhonored_by(Docker, &keep, *port).chain(unplaced).map(|(field, by)| Refusal::Unhonored { subject: subject.clone(), field, by }).collect();
        (spread.map(|counts| Run { process: reference, entry: entry.clone(), memory: *memory, cpus: *cpus, gpus: *gpus, on: counts, keep }), refused)
    }))
}
