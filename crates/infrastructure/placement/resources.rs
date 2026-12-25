use core::iter;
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
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind, ProcessReference};

use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::services::{Instance, NativeNames, collisions, duplicate_self_hosted_services, local_instances, reverse_proxy};
use crate::supervision::{container, daemon, kept_by_docker};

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
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { Self::of(app, name, process, Start::Manual).ok().map_err(PlanError::Refused) }

    pub(crate) fn of(app: &App, name: &Name, process: &Process, start: Start) -> Validated<Self, Refusal> {
        let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
        let (at, port) = (Site::from(&reference), app.serving_port(process));
        let (start, restart) = if process.run.is_task() { (Start::Manual, Restart::Never) } else { (start, Restart::Always) };
        let listening = || Some(Ready::Probe { probe: Probe::Tcp(app.source.default_port().and(port)?), within: Ready::within() });
        let ready = process.keep.ready.clone().or_else(listening);
        let keep = kept_by_docker(&at, Supervision { start, restart, ready, stop: process.keep.stop, .. }, port);
        let entry = (matches!(app.source, Source::Files(_)) && process.entry.is_some()).then(|| at.key("entry").refuse("a file server runs its own program"));
        entry.into_iter().map(Err).collect::<Validated<(), _>>().map2(keep, |(), keep| Self {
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
    let local = Site::from(Subject::Local);
    let containers = document.local.containers.iter().map(container);
    let daemons = document.local.daemons.iter().map(|stated| daemon(stated, &document.local.daemons, system, Scope::User));
    let processes = document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| Run::of(app, name, process, Start::Manual)));
    let ports = document
        .apps
        .iter()
        .flat_map(|app| app.processes().filter_map(move |(name, process)| Some((process.port?, Site::from(&ProcessReference { app: app.id.clone(), process: name.clone() }).key("port")))));
    let ports = repeated(ports, |port| format!("port {port} is stated more than once on this computer"));
    let (mut instances, unavailable) = local_instances(document, native);
    let fronted = instances.iter().any(|instance| interface(instance.category).routing == Routing::Proxied);
    let front = fronted.then(|| reverse_proxy(None, |engine| engine)).transpose();
    instances.extend(front.iter().flatten().cloned());
    let duplicates = iter::chain(duplicate_hosted_services(&Site::from(Subject::Backend), &document.hosted), duplicate_self_hosted_services(&local, &document.local.self_hosted));
    let refused = duplicates.chain(unavailable).chain(ports).chain(front.err()).chain(collisions(&instances, &Subject::Local));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    refused.map4(containers.collect(), daemons.collect(), processes.collect(), |(), containers, daemons, _: Vec<_>| Resources { containers, daemons, instances }).ok()
}

pub(crate) fn duplicate_hosted_services(within: &Site, offerings: &[HostedService]) -> Vec<Refusal> {
    let list = within.key("hosted");
    repeated(offerings.iter().enumerate().map(|(index, offering)| (offering.serves(), list.index(index))), |served| format!("more than one hosted service supplies {served}"))
}
