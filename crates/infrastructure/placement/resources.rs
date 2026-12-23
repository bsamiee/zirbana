use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::{NEBTreeMap, NEVec};
use zirbana::app::App;
use zirbana::app::process::{Once, Probe, Process, Ready, Restart, Start, Supervision};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::service::{Form, Thing};

use crate::PlanError;
use crate::catalog::{Member, Routing, interface, requirements};
use crate::keep::{Supervisor, kept, settled};
use crate::placement::{Candidates, landing};
use crate::services::{Instance, Landed, collisions, connection_copies, front, landed, members_twice, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Supervision<Start, Restart, NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let local = Site::from(Subject::Local);
    let (containers, daemons, held) = kept(&document.local.containers, &document.local.daemons, system, Scope::User, |_| Ok(()));
    let (shares, asked) = requested(&document.apps, &Subject::Local, |app| connection_copies(app.processes().map(|(_, process)| (&process.once, 1))));
    let (found, served) = landed(&shares, &document.local.members, &[], &local);
    let (mut instances, unnamed): (Vec<_>, Vec<_>) = found.into_iter().map(|Landed { engine: (category, member), shares: taken, .. }| Instance::new(None, category, taken, member)).partition_result();
    let formless = |instance: &Instance| requirements(instance.category, instance.placed).is_none();
    let unformed = instances
        .iter()
        .filter(|instance| formless(instance))
        .flat_map(|instance| instance.shares.iter().map(|share| Site::from(Subject::Owner(share.owner.clone())).refuse(format!("the engine runs no {} on a machine", instance.placed))));
    let ported = document.apps.iter().flat_map(|app| {
        app.processes.iter().filter_map(|(name, process)| {
            let port = process.port.filter(|_| !process.once.is_task())?;
            Some((port, Site::from(Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })).key("port")))
        })
    });
    let ported = repeated(ported, |port| format!("port {port} is stated more than once on this computer"));
    let processes = document.apps.iter().flat_map(|app| app.processes().filter_map(|(name, process)| resolve_run(app, name, process, Ok(()), Start::Manual).err())).flatten();
    let proxied = instances.iter().any(|instance| matches!(interface(instance.category).routing, Routing::Proxied) && !formless(instance));
    let (proxy, unfitted) = proxied.then(|| front(None, core::convert::identity)).transpose().map_or_else(|refused| (None, Some(refused)), |proxy| (proxy.flatten(), None));
    let mut refused = forms_twice(&Site::from(Subject::Backend), &document.forms);
    refused.extend(members_twice(&local, &document.local.members));
    refused.extend(held.into_iter().chain(asked).chain(served).chain(unnamed).chain(unformed).chain(ported).chain(processes).chain(unfitted));
    instances.extend(proxy);
    refused.extend(collisions(&instances, &Subject::Local));
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}

pub(crate) fn forms_twice(within: &Site, forms: &[Form]) -> Vec<Refusal> {
    let list = within.key("forms");
    repeated(forms.iter().enumerate().map(|(index, form)| (form.serves(), list.index(index))), |served| format!("more than one form serves {served}"))
}

// --- [WORKLOADS] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run<Assignment = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub process: ProcessReference,
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub once: Once,
    pub on: Assignment,
    pub keep: Supervision<Start, Restart, NonZero<u16>>,
}

impl<Assignment> Run<Assignment> {
    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Subject::Process(self.process.clone()), "needs an `entry`")),
        }
    }
}

impl Run<()> {
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { resolve_run(app, name, process, Ok(()), Start::Manual).map_err(PlanError::Refused) }
}

fn resolve_run<A>(app: &App, name: &Name, process: &Process, on: Result<A, Refusal>, start: Start) -> Result<Run<A>, NEVec<Refusal>> {
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let at = Site::from(Subject::Process(reference.clone()));
    let (task, port) = (process.once.is_task(), app.serving_port(process));
    let (start, restart) = if task { (Start::Manual, Restart::Never) } else { (start, Restart::Always) };
    let listening = || Some(Ready::Probe { probe: Probe::Tcp(app.source.default_port().and(port)?), within: Ready::within() });
    let ready = process.keep.ready.clone().or_else(listening).filter(|_| !task);
    let keep = Supervisor::Docker.keeps(&at, Supervision { start, restart, ready, stop: process.keep.stop, .. }, port);
    let entry = (matches!(app.source, Source::Files(_)) && process.entry.is_some()).then(|| at.key("entry").refuse("a file server runs its own program"));
    let (keep, on) = settled(keep, on, entry)?;
    Ok(Run {
        process: reference,
        entry: process.entry.clone(),
        port,
        published: (!task).then_some(process.port).flatten(),
        memory: process.memory,
        cpus: process.cpus,
        gpus: process.gpus,
        once: process.once.clone(),
        on,
        keep,
    })
}

pub(crate) fn processes(environment: &Environment, here: &[&App]) -> (Vec<Run<Candidates>>, Vec<Refusal>) {
    let stated = here.iter().flat_map(|app| app.processes().map(move |(name, process)| (*app, name, process)));
    let runs = stated.map(|(app, name, process)| {
        let thing = Thing::Process(ProcessReference { app: app.id.clone(), process: name.clone() });
        let on = landing(environment, &thing, if process.once.is_task() { 1 } else { usize::MAX });
        resolve_run(app, name, process, on, Start::Boot)
    });
    let (runs, faults): (Vec<_>, Vec<_>) = runs.partition_result();
    (runs, faults.into_iter().flatten().collect())
}
