use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::process::{Lifecycle, Trigger};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Lifetime, Run};
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Duration, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedAddress, RecordedName};
use zirbana_provisioning::record::Request;
use zirbana_service_manager::supervision::Logs;
use zirbana_state::exchange::Receipt;
use zirbana_state::records::Fingerprint;

use super::registration::Registration;
use super::{Infrastructure, Rewrite, Staged};
use crate::state::Snapshot;
use crate::state::release::BuildInputs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRAMS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Program {
    pub environment: Option<Fingerprint>,
    pub sources: BTreeMap<String, String>,
    pub files: BTreeMap<String, ProgramFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramFile {
    pub source: String,
    pub identity: Fingerprint,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Generation {
    pub instance: RecordedName,
    pub role: String,
    pub rotation: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Uuid>,
}

// --- [ARTIFACTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Artifacts {
    Image(Option<ImageDigest>),
    Captured(BuildInputs),
    Copy { from: ImageDigest, inputs: BuildInputs },
    Checkout(Option<String>),
}

// --- [PROCESSES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Process {
    pub artifacts: Option<Artifacts>,
    pub entry: Option<NEVec<String>>,
    pub run: Trigger,
    pub inputs: Option<String>,
    pub timeout: Option<Duration>,
    pub on: BTreeMap<ComputeTarget, NonZero<usize>>,
    pub port: Option<NonZero<u16>>,
    pub api: Option<String>,
    pub published: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
    pub gpus: Option<NonZero<u16>>,
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>>,
    pub keep: Lifecycle<NonZero<u16>>,
    pub routed: bool,
    pub settings: Option<Fingerprint>,
    pub program: Program,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum ProcessOutputs {
    Copies(Containers),
    Task(TaskRun),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite, derive_more::Deref, derive_more::From)]
#[serde(transparent)]
pub struct Containers(pub BTreeMap<ComputeTarget, BTreeMap<String, String>>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Attempt {
    Due(Address),
    Started(TaskRun),
    Retired(Purpose),
}

impl Staged for Attempt {
    fn stage(&self) -> &'static str {
        match self {
            Self::Due(_) => "due",
            Self::Started(TaskRun { exit: None, .. }) => "started",
            Self::Started(TaskRun { exit: Some(_), .. }) => "ended",
            Self::Retired(_) => "retired",
        }
    }

    fn exclusion(&self, _: &Name) -> Option<String> { None }

    fn effect<'request>(&'request self, address: &'request Address, _: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        match self {
            Self::Started(run @ TaskRun { purpose: Purpose::Release { .. }, .. }) => Some(Box::new(move |state: &mut Snapshot| drop(state.last_runs.insert(address.clone(), run.clone())))),
            Self::Started(TaskRun { purpose: Purpose::Seed(_), .. }) | Self::Due(_) | Self::Retired(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRun {
    pub purpose: Purpose,
    pub target: Option<ComputeTarget>,
    pub id: String,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub timeout: Option<Duration>,
    pub exit: Option<Exit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exit {
    pub status: u32,
    pub cause: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Purpose {
    Release { contents: Fingerprint, data: Fingerprint },
    Seed(Address),
}

// --- [CONTAINERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Container {
    pub on: Option<ComputeTarget>,
    pub image: Option<ImageDigest>,
    pub command: Option<NEVec<String>>,
    pub run: Run,
    pub timeout: Option<Duration>,
    pub lifetime: Lifetime,
    pub after: BTreeSet<Address>,
    pub port: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
    pub mounts: BTreeMap<MountPath, Id<{ Kind::Volume }>>,
    pub keep: Lifecycle<NonZero<u16>>,
    pub keep_running: bool,
    pub logs: Logs<Size>,
    pub journal: bool,
    pub routed: bool,
    pub program: Program,
    pub credentials: BTreeSet<Generation>,
    pub imports: BTreeMap<RecordedAddress, Receipt>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
}

// --- [COMMANDS]

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub registration: Option<Registration>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Commands {
    pub registrations: BTreeMap<Address, Registration>,
}
