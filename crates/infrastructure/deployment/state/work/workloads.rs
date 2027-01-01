use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::source::ImageDigest;
use zirbana::container;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedAddress, RecordedName};
use zirbana_placement::{candidates::Assignment, resources};
use zirbana_provisioning::record::Request;
use zirbana_service_manager::runs::Exit;
use zirbana_state::exchange::Receipt;
use zirbana_state::records::Fingerprint;

use super::{Infrastructure, Rewrite, stored};
use crate::state::Snapshot;
use crate::state::release::BuildInputs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRAMS]

#[stored(Default)]
pub struct Program {
    pub environment: Option<Fingerprint> = None,
    pub sources: BTreeMap<String, String> = BTreeMap::new(),
    pub files: BTreeMap<String, ProgramFile> = BTreeMap::new(),
}

#[stored]
pub struct ProgramFile {
    pub source: String,
    pub identity: Fingerprint,
}

#[stored(PartialOrd, Ord)]
pub struct Generation {
    pub instance: RecordedName,
    pub role: String,
    pub rotation: Option<Uuid> = None,
    pub server: Option<Uuid> = None,
}

#[stored]
pub enum Artifacts {
    Image(Option<ImageDigest>),
    Captured(BuildInputs),
    Copy { from: ImageDigest, inputs: BuildInputs },
    Checkout(Option<String>),
}

// --- [PROCESSES]

#[stored]
pub struct Process {
    #[serde(flatten)]
    pub run: resources::Run,
    pub artifacts: Option<Artifacts> = None,
    pub inputs: Option<String> = None,
    pub api: Option<String> = None,
    pub routed: bool = false,
    pub settings: Option<Fingerprint> = None,
    pub program: Program,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ExclusiveUse")]
pub enum Exclusive {
    #[display("both need host port {_0}")]
    Port(NonZero<u16>),
    #[display("both need a GPU")]
    Gpu,
    #[display("both write to {_0}")]
    Volume(Id<{ Kind::Volume }>),
    #[display("both write to the volume of the image at {_0}")]
    ImageVolume(String),
}

impl Exclusive {
    pub(crate) fn of<'mounts>(published: Option<NonZero<u16>>, gpus: Option<NonZero<u16>>, unshared: impl Iterator<Item = &'mounts Id<{ Kind::Volume }>>) -> BTreeSet<Self> {
        published.map(Self::Port).into_iter().chain(gpus.map(|_| Self::Gpu)).chain(unshared.cloned().map(Self::Volume)).collect()
    }
}

#[stored(strum::EnumTryAs)]
pub enum Attempt {
    Due(Purpose),
    Started(TaskRun),
}

impl Attempt {
    pub(crate) const fn purpose(&self) -> &Purpose {
        match self {
            Self::Due(purpose) | Self::Started(TaskRun { purpose, .. }) => purpose,
        }
    }

    pub(super) const fn stage(&self) -> &'static str {
        match self {
            Self::Due(_) => "due",
            Self::Started(TaskRun { exit: None, .. }) => "started",
            Self::Started(TaskRun { exit: Some(_), .. }) => "ended",
        }
    }

    pub(super) fn effect(&self, address: &Address, _: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let released = if let Self::Started(run @ TaskRun { purpose: Purpose::Release { .. }, .. }) = self { Some(run) } else { None };
        released.map(|run| move |state: &mut Snapshot| drop(state.last_runs.insert(address.clone(), run.clone())))
    }
}

#[stored(schemars::JsonSchema)]
pub struct TaskRun {
    pub purpose: Purpose,
    pub target: Option<ComputeTarget>,
    pub id: String,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub timeout: Option<Duration>,
    pub exit: Option<Exit>,
}

#[stored(schemars::JsonSchema, strum::EnumTryAs)]
pub enum Purpose {
    Release { contents: Fingerprint, data: Fingerprint },
    Seed(Address),
}

// --- [CONTAINERS]

#[stored(flattened)]
pub struct Container {
    pub on: Assignment,
    #[serde(flatten)]
    pub declared: container::Container<(), Option<ImageDigest>>,
    pub journal: bool = false,
    pub routed: bool = false,
    pub program: Program,
    pub credentials: BTreeSet<Generation> = BTreeSet::new(),
    pub imports: BTreeMap<RecordedAddress, Receipt> = BTreeMap::new(),
    pub entrances: BTreeSet<Id<{ Kind::Machine }>> = BTreeSet::new(),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite, derive_more::Deref, derive_more::From)]
#[serde(transparent)]
pub struct Containers(pub BTreeMap<ComputeTarget, BTreeMap<String, String>>);

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Exit }
