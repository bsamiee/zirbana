use core::num::NonZero;

use nonempty_collections::{NEBTreeMap, NEVec};
use serde::Serialize;
use validated::Validated;
use zirbana::app::App;
use zirbana::app::process::{Cpus, Probe, Process, Ready, Restart, Start, Supervision, Trigger};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ProcessReference};

use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::services::{Instance, NativeNames, collisions, local_instances, reverse_proxy};
use crate::supervision::{addressed, container, daemon};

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
    pub cpus: Option<Cpus>,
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
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { Self::of(app, ProcessReference { app: app.id.clone(), process: name.clone() }, process, Start::Manual).map_err(|refused| PlanError::Refused(NEVec::new(refused))) }

    pub(crate) fn of(app: &App, reference: ProcessReference, process: &Process, start: Start) -> Result<Self, Refusal> {
        let (at, port) = (Site::from(&reference), app.serving_port(process));
        let (start, restart) = if process.run.is_task() { (Start::Manual, Restart::Never) } else { (start, Restart::Always) };
        let listening = || Some(Ready::Probe { probe: Probe::Tcp(app.source.default_port().and(port)?), within: Ready::within() });
        let ready = process.keep.ready.clone().or_else(listening);
        let keep = addressed(&at, Supervision { start, restart, ready, stop: process.keep.stop, .. }, port)?;
        Ok(Self {
            process: reference,
            entry: process.entry.clone(),
            port,
            published: port.and(process.port),
            memory: process.memory,
            cpus: process.cpus,
            gpus: process.gpus,
            trigger: process.run.clone(),
            on: (),
            keep,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os, native: &NativeNames) -> Result<Resources, NEVec<Refusal>> {
    let containers = document.local.containers.iter().map(container);
    let daemons = document.local.daemons.iter().map(|stated| daemon(stated, system, Scope::User));
    let processes = document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| Run::of(app, ProcessReference { app: app.id.clone(), process: name.clone() }, process, Start::Manual)));
    let ports = document
        .apps
        .iter()
        .flat_map(|app| app.processes().filter_map(move |(name, process)| Some((process.port?, Site::from(&ProcessReference { app: app.id.clone(), process: name.clone() }).key("port")))));
    let ports = repeated(ports, |port| format!("port {port} is stated more than once on this computer"));
    let (mut instances, unavailable) = local_instances(document, native);
    let fronted = instances.iter().any(|instance| interface(instance.category).routing == Routing::Proxied);
    let front = fronted.then(|| reverse_proxy(None, |engine| engine)).transpose();
    instances.extend(front.iter().flatten().cloned());
    let refused = unavailable.into_iter().chain(ports).chain(front.err()).chain(collisions(&instances, &Subject::Local));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    refused.map4(containers.collect(), daemons.collect(), processes.collect(), |(), containers, daemons, _: Vec<_>| Resources { containers, daemons, instances }).ok()
}
