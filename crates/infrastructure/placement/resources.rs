use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::daemon::{Daemon, Supervision};
use zirbana::errors::Subject;
use zirbana::file::MountPath;
use zirbana::quantities::{Cpus, Duration, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::volume::Volume;
use zirbana::{app::source::Source, container::Container};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::PlanError;
use crate::candidates::{Assignment, Stage};
use crate::errors::UnconnectedReason;
use crate::services::Instance;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<On: Stage = ()> {
    pub containers: Vec<Container<Lifecycle<NonZero<u16>>, On::Program>>,
    pub daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On::Program>>,
    pub instances: Vec<Instance<On::Server>>,
    pub volumes: Vec<Volume<On>>,
}

impl<On: Stage> Resources<On> {
    pub(crate) fn retained(&self, includes: impl Fn(&Address) -> bool) -> Self {
        Self {
            containers: self.containers.iter().filter(|container| includes(&(&container.id).into())).cloned().collect(),
            daemons: self.daemons.iter().filter(|daemon| includes(&(&daemon.id).into())).cloned().collect(),
            instances: self.instances.iter().filter(|instance| includes(&instance.address())).cloned().collect(),
            volumes: self.volumes.iter().filter(|volume| includes(&(&volume.id).into())).cloned().collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, zirbana::Rewrite)]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Run<On = Assignment> {
    pub process: ProcessReference,
    #[schemars(with = "Option<Vec<String>>")]
    pub entry: Option<NEVec<String>> = None,
    pub port: Option<NonZero<u16>> = None,
    pub published: Option<NonZero<u16>> = None,
    pub memory: Option<Size> = None,
    pub cpus: Option<Cpus> = None,
    pub gpus: Option<NonZero<u16>> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>> = BTreeMap::new(),
    #[serde(rename = "run")]
    pub trigger: Trigger,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Duration> = None,
    pub on: On,
    pub keep: Lifecycle<NonZero<u16>>,
}

impl<On> Run<On> {
    pub fn address(&self) -> Address { Address::from(&self.process) }

    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Dockerfile(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Subject::from(&self.process), UnconnectedReason::Entry)),
        }
    }
}

impl Run<()> {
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
