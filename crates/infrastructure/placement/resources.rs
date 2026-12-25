use core::iter;
use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::{NEBTreeMap, NEVec};
use serde::Serialize;
use zirbana::app::App;
use zirbana::app::process::{Probe, Process, Ready, Restart, Start, Supervision, Trigger};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::hosting::{HostedService, Workload};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ProcessReference};

use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::errors::none;
use crate::placement::{Candidates, candidates_for};
use crate::services::{Instance, NativeNames, collisions, duplicate_self_hosted_services, local_instances, reverse_proxy};
use crate::supervision::{Supervisor, settled, supervised};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<M = (), P = ServiceEngine> {
    pub containers: Vec<Container<Supervision<Start, Restart, NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Run<Assignment = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub process: ProcessReference,
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    #[serde(rename = "run")]
    pub trigger: Trigger,
    pub on: Assignment,
    pub keep: Supervision<Start, Restart, NonZero<u16>>,
}

impl Resources {
    #[must_use]
    pub fn dependencies(&self, document: &Document) -> Dependencies { Dependencies::new(&document.apps, self) }
}

impl<Assignment> Run<Assignment> {
    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Subject::from(&self.process), "needs an `entry`")),
        }
    }
}

impl Run<()> {
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { resolve_run(app, name, process, Ok(()), Start::Manual).map_err(PlanError::Refused) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os, native: &NativeNames) -> Result<Resources, NEVec<Refusal>> {
    let local = Site::from(Subject::Local);
    let (containers, daemons, held) = supervised(&document.local.containers, &document.local.daemons, system, Scope::User, |_| Ok(()));
    let (mut instances, unavailable) = local_instances(document, native);
    let ports = document.apps.iter().flat_map(|app| {
        app.processes.iter().filter(|(_, process)| !process.run.is_task()).filter_map(|(name, process)| {
            let at = Site::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
            Some((process.port?, at.key("port")))
        })
    });
    let ports = repeated(ports, |port| format!("port {port} is stated more than once on this computer"));
    let processes = document.apps.iter().flat_map(|app| app.processes().filter_map(|(name, process)| resolve_run(app, name, process, Ok(()), Start::Manual).err())).flatten();
    let fronted = instances.iter().any(|instance| matches!(interface(instance.category).routing, Routing::Proxied));
    let (proxies, unnamed): (Vec<_>, Vec<_>) = fronted.then(|| reverse_proxy(None, |engine| engine)).into_iter().partition_result();
    instances.extend(proxies);
    let duplicates = iter::chain(duplicate_hosted_services(&Site::from(Subject::Backend), &document.hosted), duplicate_self_hosted_services(&local, &document.local.self_hosted));
    let collisions = collisions(&instances, &Subject::Local);
    none(duplicates.chain(held).chain(unavailable).chain(ports).chain(processes).chain(unnamed).chain(collisions))?;
    Ok(Resources { containers, daemons, instances })
}

pub(crate) fn duplicate_hosted_services(within: &Site, offerings: &[HostedService]) -> Vec<Refusal> {
    let list = within.key("hosted");
    repeated(offerings.iter().enumerate().map(|(index, offering)| (offering.serves(), list.index(index))), |served| format!("more than one hosted service supplies {served}"))
}

fn resolve_run<A>(app: &App, name: &Name, process: &Process, on: Result<A, Refusal>, start: Start) -> Result<Run<A>, NEVec<Refusal>> {
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let at = Site::from(&reference);
    let (task, port) = (process.run.is_task(), app.serving_port(process));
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
        trigger: process.run.clone(),
        on,
        keep,
    })
}

pub(crate) fn processes(environment: &Environment, here: &[&App]) -> (Vec<Run<Candidates>>, Vec<Refusal>) {
    let stated = here.iter().flat_map(|app| app.processes().map(move |(name, process)| (*app, name, process)));
    let (runs, faults): (Vec<_>, Vec<_>) = stated
        .map(|(app, name, process)| {
            let workload = Workload::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
            let on = candidates_for(environment, &workload, if process.run.is_task() { 1 } else { usize::MAX });
            resolve_run(app, name, process, on, Start::Boot)
        })
        .partition_result();
    (runs, faults.into_iter().flatten().collect())
}
