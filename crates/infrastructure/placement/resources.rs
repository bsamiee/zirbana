use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::app::App;
use zirbana::app::process::{AppProcess, Lifecycle, Trigger};
use zirbana::daemon::Daemon;
use zirbana::file::MountPath;
use zirbana::hosting::Place;
use zirbana::quantities::{Cpus, Duration, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::volume::Volume;
use zirbana::{app::source::Source, container::Container};
use zirbana_service_manager::supervision::Scope;

use crate::PlanError;
use crate::candidates::{Assignment, Stage};
use crate::errors::UnconnectedReason;
use crate::services::Instance;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<On: Stage = ()> {
    pub containers: Vec<Container<On::Program>>,
    pub daemons: Vec<Daemon<Scope, On::Program>>,
    pub instances: Vec<Instance<On::Server>>,
    pub volumes: Vec<Volume<On>>,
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
    pub keep: Lifecycle,
}

impl Run<()> {
    pub fn of(process: AppProcess<'_>, rule: Option<&Place>) -> Self {
        Self {
            process: process.reference(),
            entry: process.entry.clone(),
            port: process.serving_port(),
            published: process.port,
            memory: rule.and_then(|rule| rule.memory).or(process.memory),
            cpus: rule.and_then(|rule| rule.cpus).or(process.cpus),
            gpus: rule.and_then(|rule| rule.gpus).or(process.gpus),
            mounts: process.mounts.clone(),
            trigger: process.run.clone(),
            timeout: process.timeout,
            on: (),
            keep: process.lifecycle(),
        }
    }
}

impl<On> Run<On> {
    pub fn address(&self) -> Address { Address::from(&self.process) }

    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Dockerfile(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::unconnected(Address::from(&self.process), UnconnectedReason::Entry)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn runs<'app>(apps: impl IntoIterator<Item = &'app App>) -> impl Iterator<Item = Run<()>> { apps.into_iter().flat_map(App::processes).map(|process| Run::of(process, None)) }
