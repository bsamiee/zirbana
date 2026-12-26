use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEBTreeMap, NEVec};
use serde::Serialize;
use validated::Validated;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::daemon::{Daemon, Supervision};
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::volume::{self, MountPath, Volume};
use zirbana::{app::source::Source, container::Container};
use zirbana::{
    project::Document,
    quantities::{Cpus, Duration, Size},
};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface};
use crate::dependencies::Dependencies;
use crate::services::{Instance, NativeNames, collisions, local_instances, reverse_proxy};
use crate::supervision::{resolve_container, resolve_daemon};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<M = (), P = ServiceEngine> {
    pub containers: Vec<Container<Lifecycle<NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
    pub volumes: Vec<Volume<M>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Run<Assignment = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub process: ProcessReference,
    #[schemars(with = "Option<Vec<String>>")]
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
    pub gpus: Option<NonZero<u16>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>>,
    #[serde(rename = "run")]
    pub trigger: Trigger,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration>,
    pub on: Assignment,
    pub keep: Lifecycle<NonZero<u16>>,
}

impl Resources {
    #[must_use]
    pub fn dependencies(&self, document: &Document) -> Dependencies { Dependencies::new(&document.apps, self, true) }
}

impl<Assignment> Run<Assignment> {
    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Dockerfile(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Subject::from(&self.process), "needs an `entry`")),
        }
    }
}

impl Run<()> {
    #[must_use]
    pub fn of(app: &App, reference: ProcessReference, process: &Process) -> Self {
        let port = app.serving_port(process);
        Self {
            process: reference,
            entry: process.entry.clone(),
            port,
            published: process.port,
            memory: process.memory,
            cpus: process.cpus,
            gpus: process.gpus,
            mounts: process.mounts.clone(),
            trigger: process.run.clone(),
            timeout: process.timeout,
            on: (),
            keep: process.keep.clone().at(port),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn runs<'app>(apps: impl IntoIterator<Item = &'app App>) -> impl Iterator<Item = Run<()>> {
    apps.into_iter().flat_map(move |app| app.processes().map(move |(name, process)| Run::of(app, ProcessReference { app: app.id.clone(), process: name.clone() }, process)))
}

pub fn resolved(document: &Document, system: Os, native: &NativeNames) -> Result<Resources, NEVec<Refusal>> {
    let local = &document.local;
    let supervised = local.daemons.iter().map(|stated| resolve_daemon(stated, system, Scope::User));
    let ports = runs(&document.apps).filter_map(|run| Some((run.published?, Site::from(&run.process).key("port"))));
    let ports = repeated(ports, |port| format!("port {port} is stated more than once on this computer"));
    let (mut instances, unavailable) = local_instances(document, native);
    let fronted = instances.iter().any(|instance| instance.placed.is_runnable() && interface(instance.category).routing == Routing::Proxied);
    instances.extend(fronted.then(|| reverse_proxy(None, |engine| engine)));
    let refused = unavailable.into_iter().chain(ports).chain(collisions(&instances, &Subject::Local)).chain(volume::processes(&document.apps, &local.volumes));
    let refused = refused.map(Err).collect::<Validated<(), _>>();
    refused.map2(supervised.collect(), |(), daemons| Resources { containers: local.containers.iter().map(resolve_container).collect(), daemons, instances, volumes: local.volumes.clone() }).ok()
}
