use core::error::Error;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde_json::Value;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, RecordedName};
use zirbana::resource::Copies;
use zirbana::resource::postgres::TablePattern;
use zirbana_backup::Subject;
use zirbana_jobs::postgres::schema::Discarded;
use zirbana_object_storage::BucketRestore;
use zirbana_postgres::backup::ExcludedExtension;
use zirbana_postgres::docker::{self, ArchiveReader};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::procedure::{Cause, Undo, Withdrawal};
use zirbana_provisioning::record::Request;
use zirbana_service_manager::ServiceId;
use zirbana_valkey::Engine;
use zirbana_valkey::container::Capacity;

use super::{Infrastructure, stored};
use crate::definition::disclosure::Withheld;
use crate::state::Snapshot;
use crate::state::availability::{AwaitedArchive, AwaitedSource};
use crate::state::copies::{CopiedResource, PublishedCopy};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATA]

#[stored(PartialOrd, Ord, schemars::JsonSchema, derive_more::Display)]
pub enum Data {
    Database(Database),
    KeyValue(RecordedName),
    #[display("{instance}/{namespace}")]
    Keys {
        instance: RecordedName,
        namespace: String,
    },
    #[display("{owner}")]
    Bucket {
        owner: Address,
        instance: RecordedName,
        name: String,
        writable: bool,
    },
    Volume(Address),
}

#[stored(PartialOrd, Ord, schemars::JsonSchema, derive_more::Display)]
#[display("{instance}/{name}")]
pub struct Database {
    pub instance: RecordedName,
    pub name: String,
}

#[stored(PartialOrd, Ord, schemars::JsonSchema, derive_more::Display)]
pub enum Selector {
    Database(Database),
    Resource(Address),
}

impl FromStr for Selector {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> { text.parse().map(Self::Database).or_else(|_| text.parse().map(Self::Resource)) }
}

impl FromStr for Database {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        let parts = text.split_once('/').and_then(|(instance, name)| Some(Self { instance: Name::try_new(instance).ok()?.into(), name: name.to_owned() }));
        parts.ok_or_else(|| InvalidValue::new("a database in its service, such as `main/shop_db`", text))
    }
}

// --- [COPIES]

#[stored]
pub struct Copying {
    pub environment: Option<RecordedName> = None,
    pub schedules: bool = false,
    pub resources: BTreeSet<Address> = BTreeSet::new(),
}

#[stored]
pub struct Load {
    pub resources: Vec<Resource> = Vec::new(),
    pub published: PublishedCopy,
}

impl Load {
    pub(crate) fn databases(&self) -> impl Iterator<Item = (&Resource, &docker::Restoration)> { self.resources.iter().filter_map(|resource| Some((resource, resource.restoration.as_ref()?))) }

    pub(crate) fn overwritten(&self) -> impl Iterator<Item = &Resource> { self.resources.iter().filter(|resource| resource.restoration.is_none()) }

    pub(crate) fn published(&self, cleared: &BTreeMap<Address, Cleared>) -> PublishedCopy {
        let resources = self.published.resources.iter().map(|(owner, resource)| (owner.clone(), CopiedResource { cleared: cleared.get(owner).cloned(), ..resource.clone() }));
        PublishedCopy { resources: resources.collect(), ..self.published.clone() }
    }
}

#[stored]
pub struct Resource {
    pub owner: Address,
    pub data: Data,
    pub omission: Option<Omission> = None,
    pub restoration: Option<docker::Restoration> = None,
}

#[stored]
pub enum Omission {
    Tables(BTreeSet<TablePattern>),
    Names(Copies),
}

#[stored(stage)]
pub enum LoadStage {
    Loading { overwritten: usize },
    Exchanging,
    Forgetting { databases: BTreeMap<Address, docker::Restoration<docker::Installed>>, cleared: BTreeMap<Address, Cleared> },
    Undoing { overwritten: usize, reason: String },
}

impl LoadStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match self {
            Self::Loading { overwritten } => Undo::Stage(Self::Undoing { overwritten, reason: cause.to_string() }),
            Self::Exchanging | Self::Forgetting { .. } => Undo::Irreversible,
            undoing @ Self::Undoing { .. } => Undo::Stage(undoing),
        }
    }

    pub(super) fn effect(&self, _: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (load, result) = (request.work_of::<Load>()?, &request.outcome.as_ref()?.result);
        let has_ended = matches!((self, result), (Self::Forgetting { .. }, Ok(_)) | (Self::Undoing { .. }, Err(_)));
        has_ended.then_some(move |state: &mut Snapshot| match self {
            Self::Forgetting { cleared, .. } => state.publish_copy(load.published(cleared)),
            Self::Undoing { overwritten, .. } => state.abandon_copy(&load.overwritten().take(*overwritten).map(|resource| resource.owner.clone()).collect()),
            Self::Loading { .. } | Self::Exchanging => (),
        })
    }
}

#[stored(Default, schemars::JsonSchema)]
#[schemars(rename = "ClearedCopy")]
pub struct Cleared {
    pub database: Vec<docker::Cleared> = Vec::new(),
    pub excluded: BTreeSet<ExcludedExtension> = BTreeSet::new(),
    #[schemars(with = "BTreeMap<String, BTreeMap<String, u64>>")]
    pub jobs: BTreeMap<String, Discarded> = BTreeMap::new(),
}

// --- [RECOVERY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RestorePhase {
    pub has_paused: bool = false,
    pub finishes_alone: bool = false,
    pub begins_unclaimed: bool = false,
}

pub(crate) trait RecoveryStage: Clone + PartialEq {
    const FIRST: Self;

    fn phase(&self) -> RestorePhase;

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self>;

    fn withdrawn(self, withdrawal: &Withdrawal) -> Option<Self> {
        match self.clone().undo::<!>(Cause::Withdrawn(withdrawal)) {
            Undo::Stage(stage) => Some(stage),
            Undo::Nothing => Some(self),
            Undo::Irreversible => None,
        }
    }
}

pub(super) fn exclusion(stage: &impl RecoveryStage, environment: &Name) -> Option<String> {
    let RestorePhase { has_paused, finishes_alone, .. } = stage.phase();
    let next = if finishes_alone { "A controller finishes it. Without one, repeat" } else { "Repeat" };
    has_paused.then(|| format!("{next} its `backup restore` command, apply its saved plan, or give it up. `backup restore {environment} --withdraw` says what that leaves"))
}

// --- [RESTORES]

#[stored(schemars::JsonSchema)]
pub struct Restoration {
    pub id: Uuid,
    pub backend: RecordedName,
    pub environment: RecordedName,
    #[schemars(with = "Store")]
    pub store: Withheld<Store>,
    pub scope: RestoreScope,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    pub unsent: BTreeSet<String> = BTreeSet::new(),
    pub entries: Vec<RestoredData>,
}

#[stored(schemars::JsonSchema, derive_more::Display)]
pub enum RestoreScope {
    Selected(Selector),
    #[display("instance:{_0}")]
    Server(RecordedName),
    #[display("databases and key-value stores")]
    Databases,
    #[display("data of lost machines")]
    MachineRecovery,
}

#[stored(schemars::JsonSchema)]
#[schemars(rename = "Entry")]
pub struct RestoredData {
    pub data: Data,
    pub source: RestoreSource,
    pub owners: BTreeSet<Address>,
    pub borrowers: BTreeSet<EnvironmentAddress> = BTreeSet::new(),
    pub recovery: Option<Uuid>,
    pub change: DataChange,
    pub space: Option<RequiredSpace> = None,
    pub former_archives: Vec<FormerArchive> = Vec::new(),
}

#[stored(Copy, schemars::JsonSchema)]
pub struct RequiredSpace {
    pub bytes: u64,
    pub available: Option<u64> = None,
}

#[stored(schemars::JsonSchema)]
#[serde(tag = "kind")]
pub enum RestoreSource {
    Archive { archive: zirbana_backup::Archive, on: ComputeTarget },
    Continuous { recovery: Recovery, machine: Id<{ Kind::Machine }> },
}

impl RestoreSource {
    pub(crate) const fn archive(&self) -> Option<&zirbana_backup::Archive> { if let Self::Archive { archive, .. } = self { Some(archive) } else { None } }

    pub(crate) fn target(&self) -> ComputeTarget {
        match self {
            Self::Archive { on, .. } => on.clone(),
            Self::Continuous { machine, .. } => machine.clone().into(),
        }
    }

    pub(crate) const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Archive { on: ComputeTarget::Machine(machine), .. } | Self::Continuous { machine, .. } => Some(machine),
            Self::Archive { on: ComputeTarget::Cluster(_), .. } => None,
        }
    }
}

#[stored(Copy, schemars::JsonSchema)]
pub struct FormerArchive {
    pub id: Uuid,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
}

#[stored(schemars::JsonSchema)]
#[serde(tag = "kind")]
#[schemars(rename = "Change")]
pub enum DataChange {
    Postgres {
        restoration: docker::Restoration,
        source_system: u64,
        reader: ArchiveReader,
        bytes: u64,
        required_bytes: u64,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        excluded: BTreeSet<ExcludedExtension>,
        objects: Vec<ObjectDifference>,
    },
    Recovery {
        restoration: docker::Restoration,
    },
    KeyValue {
        engine: Engine,
        volume: String,
        #[schemars(with = "Option<String>")]
        created: Option<Timestamp>,
        current_keys: u64,
        archived_keys: u64,
        capacity: Capacity,
    },
    Bucket {
        restore: BucketRestore,
    },
    Volume {
        volume: String,
        #[schemars(with = "Option<String>")]
        created: Option<Timestamp>,
    },
    Claim {
        cluster: Id<{ Kind::Cluster }>,
        claim: String,
        uid: String,
    },
}

#[stored(schemars::JsonSchema)]
pub struct ObjectDifference {
    pub object: String,
    pub archive: Value,
    pub current: Value,
}

#[stored(stage)]
pub enum RestoreStage {
    Reserving,
    Loading { loaded: BTreeSet<usize> },
    Pausing(Pause),
    Sealing(Pause),
    Exchanging { pause: Pause, writes: BTreeMap<usize, Write> },
    Resuming { pause: Pause, writes: BTreeMap<usize, Write>, withdrawn: Option<String> },
    Activating { owners: BTreeSet<Address>, completed: CompletedRestore },
    Undoing { pause: Option<Pause>, reason: String },
}

impl RecoveryStage for RestoreStage {
    const FIRST: Self = Self::Reserving;

    fn phase(&self) -> RestorePhase {
        match self {
            Self::Reserving | Self::Loading { .. } => RestorePhase { .. },
            Self::Pausing(_) | Self::Sealing(_) | Self::Exchanging { .. } => RestorePhase { has_paused: true, .. },
            Self::Resuming { .. } | Self::Undoing { pause: Some(_), .. } => RestorePhase { has_paused: true, finishes_alone: true, .. },
            Self::Activating { .. } | Self::Undoing { pause: None, .. } => RestorePhase { finishes_alone: true, .. },
        }
    }

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, &cause) {
            (Self::Reserving | Self::Loading { .. }, _) => Undo::Stage(Self::Undoing { pause: None, reason: cause.to_string() }),
            (Self::Pausing(pause) | Self::Sealing(pause), _) => Undo::Stage(Self::Undoing { pause: Some(pause), reason: cause.to_string() }),
            (Self::Resuming { pause, writes, withdrawn: Some(reason) }, Cause::Withdrawn(_)) =>
                Undo::Stage(Self::Resuming { pause: Pause { writers: BTreeMap::new(), ..pause }, writes, withdrawn: Some(reason) }),
            (Self::Exchanging { pause, writes } | Self::Resuming { pause, writes, withdrawn: None }, Cause::Withdrawn(_)) =>
                Undo::Stage(Self::Resuming { pause, writes, withdrawn: Some(cause.to_string()) }),
            (Self::Activating { completed, .. }, Cause::Withdrawn(_)) => {
                let withdrawn = completed.withdrawn.or_else(|| Some(cause.to_string()));
                Undo::Stage(Self::Activating { owners: BTreeSet::new(), completed: CompletedRestore { withdrawn, ..completed } })
            }
            (Self::Undoing { pause: Some(_), reason }, Cause::Withdrawn(_)) => Undo::Stage(Self::Undoing { pause: None, reason }),
            (Self::Undoing { pause: None, .. }, Cause::Withdrawn(_)) => Undo::Nothing,
            (Self::Exchanging { .. } | Self::Resuming { .. } | Self::Activating { .. } | Self::Undoing { .. }, Cause::Failed(_)) => Undo::Irreversible,
        }
    }
}

impl RestoreStage {
    #[expect(clippy::unused_self, reason = "the table of kinds asks every stage for its effect")]
    pub(super) fn effect(&self, _: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (restoration, completed) = (request.work_of::<Restoration>()?, request.outputs_of::<Restoration>()?);
        let lost = completed.outcomes.iter().filter(|(_, outcome)| **outcome == RestoreOutcome::Lost).filter_map(|(&index, _)| restoration.entries.get(index));
        let lost = lost.filter_map(|entry| Some((entry, entry.source.archive()?, entry.source.machine()?.clone())));
        let lost = NEVec::try_from_vec(lost.collect::<Vec<_>>())?;
        Some(move |state: &mut Snapshot| {
            lost.into_iter().for_each(|(RestoredData { data, owners, .. }, archive, machine)| {
                let awaited = AwaitedArchive { reservation: request.id, store: restoration.store.clone(), source: AwaitedSource::Archive(archive.clone()), owners: owners.clone() };
                state.conditions.entry(machine).or_default().awaiting.insert(data.clone(), awaited);
            });
        })
    }
}

#[stored(Default)]
pub struct Pause {
    pub writers: BTreeMap<Id<{ Kind::Machine }>, PausedWriters> = BTreeMap::new(),
    pub deploys: BTreeSet<Address> = BTreeSet::new(),
}

#[stored]
pub enum Write {
    Begun,
    Completed(Option<Box<docker::Restoration<docker::Installed>>>),
    Unreached,
}

#[stored(Default)]
pub struct PausedWriters {
    pub host_key: Option<String> = None,
    pub containers: BTreeMap<String, Address> = BTreeMap::new(),
    #[serde_as(as = "Vec<(_, _)>")]
    pub services: BTreeMap<ServiceId, PausedService> = BTreeMap::new(),
}

#[stored]
pub struct PausedService {
    pub control: Option<ControlMode> = None,
    pub enabled: bool = false,
    pub owner: Address,
}

#[stored(Copy)]
pub enum ControlMode {
    Activation,
    Service,
}

#[stored(Default)]
pub struct CompletedRestore {
    pub outcomes: BTreeMap<usize, RestoreOutcome> = BTreeMap::new(),
    pub databases: BTreeMap<usize, docker::Restoration<docker::Installed>> = BTreeMap::new(),
    pub unrelayed: BTreeSet<Database> = BTreeSet::new(),
    pub withdrawn: Option<String> = None,
}

#[stored(Copy, schemars::JsonSchema, derive_more::Display)]
pub enum RestoreOutcome {
    #[display("holds the restored data")]
    Restored,
    #[display("holds what it held before")]
    Undone,
    #[display("was partly overwritten, and its programs stay stopped until it is restored again")]
    Lost,
    #[display("was being exchanged, and ends with the contents its server has then")]
    Undecided,
    #[display("is on a lost machine, which the restore could not reach")]
    Unreached,
}

#[stored(schemars::JsonSchema)]
#[schemars(rename = "FormerDatabase")]
pub struct FormerData {
    pub data: Data,
    pub location: String,
}

zirbana::Rewrite! {
    Infrastructure:
    ArchiveReader, BucketRestore, Capacity, Discarded, Engine, ExcludedExtension, Recovery, Subject, Withheld<Store>,
    docker::Cleared, docker::Restoration, docker::Restoration<docker::Installed>, zirbana_backup::Archive,
}
