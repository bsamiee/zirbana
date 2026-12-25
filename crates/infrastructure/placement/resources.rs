use core::num::NonZero;

use nonempty_collections::{NEBTreeMap, NEVec};
use serde::Serialize;
use validated::Validated;
use zirbana::app::App;
use zirbana::app::process::{Probe, Process, Ready, Restart, Start, Supervision, Trigger};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Scope};
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::local::Local;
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
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { Ok(Self::of(app, name, process, Start::Manual)) }

    fn of(app: &App, name: &Name, process: &Process, start: Start) -> Self {
        let port = app.serving_port(process);
        let (start, restart) = if process.run.is_task() { (Start::Manual, Restart::Never) } else { (start, Restart::Always) };
        let listening = || Some(Ready::Probe { probe: Probe::Tcp(app.source.default_port().and(port)?), .. });
        let ready = process.keep.ready.clone().or_else(listening);
        Self {
            process: ProcessReference { app: app.id.clone(), process: name.clone() },
            entry: process.entry.clone(),
            port,
            published: process.port,
            memory: process.memory,
            cpus: process.cpus,
            gpus: process.gpus,
            trigger: process.run.clone(),
            on: (),
            keep: addressed(Supervision { start, restart, ready, stop: process.keep.stop, .. }, port),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn runs<'app>(apps: impl IntoIterator<Item = &'app App>, start: Start) -> impl Iterator<Item = Run<()>> {
    apps.into_iter().flat_map(move |app| app.processes().map(move |(name, process)| Run::of(app, name, process, start)))
}

pub fn resolved(document: &Document, system: Os, native: &NativeNames) -> Result<Resources, NEVec<Refusal>> {
    let Local { containers, daemons, .. } = &document.local;
    let supervised = daemons.iter().map(|stated| daemon(stated, daemons, system, Scope::User));
    let ports = runs(&document.apps, Start::Manual).filter_map(|run| Some((run.published?, Site::from(&run.process).key("port"))));
    let ports = repeated(ports, |port| format!("port {port} is stated more than once on this computer"));
    let (mut instances, unavailable) = local_instances(document, native);
    let fronted = instances.iter().any(|instance| interface(instance.category).routing == Routing::Proxied);
    let front = fronted.then(|| reverse_proxy(None, |engine| engine)).transpose();
    instances.extend(front.iter().flatten().cloned());
    let refused = unavailable.into_iter().chain(ports).chain(front.err()).chain(collisions(&instances, &Subject::Local));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    refused.map2(supervised.collect(), |(), daemons| Resources { containers: containers.iter().map(container).collect(), daemons, instances }).ok()
}
