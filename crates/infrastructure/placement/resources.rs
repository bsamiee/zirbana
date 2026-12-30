use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::Serialize;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::daemon::{Daemon, Supervision};
use zirbana::errors::Subject;
use zirbana::file::MountPath;
use zirbana::quantities::{Cpus, Duration, Size};
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::volume::Volume;
use zirbana::{app::source::Source, container::Container};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::candidates::Assignment;
use crate::errors::UnconnectedReason;
use crate::services::Instance;
use crate::{PlanError, catalog::ServiceEngine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<M = (), P = ServiceEngine, V = M> {
    pub containers: Vec<Container<Lifecycle<NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
    pub volumes: Vec<Volume<V>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Run<On = Assignment> {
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
    pub on: On,
    pub keep: Lifecycle<NonZero<u16>>,
}

impl<On> Run<On> {
    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Dockerfile(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Subject::from(&self.process), UnconnectedReason::Entry)),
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
            keep: process.lifecycle(port),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn runs<'app>(apps: impl IntoIterator<Item = &'app App>) -> impl Iterator<Item = Run<()>> {
    apps.into_iter().flat_map(move |app| app.processes().map(move |(name, process)| Run::of(app, ProcessReference { app: app.id.clone(), process: name.clone() }, process)))
}
