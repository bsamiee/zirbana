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
use zirbana_backup::{Archive, Subject};
use zirbana_jobs::postgres::schema::Discarded;
use zirbana_object_storage::BucketRestore;
use zirbana_postgres::backup::{ExcludedExtension, InventoryDifference};
use zirbana_postgres::docker::{self, RecoveredServer, RestoredCopy, Successor};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::procedure::{Cause, Undo, Withdrawal};
use zirbana_provisioning::record::{Request, State};
use zirbana_service_manager::{Control, ServiceId};
use zirbana_valkey::Engine;
use zirbana_valkey::container::{self, Capacity};

use super::{Infrastructure, stored};
use crate::definition::disclosure::Withheld;
use crate::state::Snapshot;
use crate::state::availability::{AwaitedArchive, AwaitedSource};
use crate::state::copies::{CopiedResource, DataCopy};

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
    Server(RecordedName),
}

#[stored(PartialOrd, Ord, schemars::JsonSchema, derive_more::Display)]
#[display("{instance}/{name}")]
pub struct Database {
    pub instance: RecordedName,
    pub name: String,
}

impl FromStr for Database {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        let parts = text.split_once('/').and_then(|(instance, name)| Some(Self { instance: Name::try_new(instance).ok()?.into(), name: name.to_owned() }));
        parts.ok_or_else(|| InvalidValue::new("a database in its service, such as `main/shop_db`", text))
    }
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
    pub published: DataCopy,
}

impl Load {
    pub(crate) fn databases(&self) -> impl Iterator<Item = (&Resource, &docker::Restoration)> { self.resources.iter().filter_map(|resource| Some((resource, resource.restoration.as_ref()?))) }
    pub(crate) fn overwritten(&self) -> impl Iterator<Item = &Resource> { self.resources.iter().filter(|resource| resource.restoration.is_none()) }

    pub(crate) fn published(&self, cleared: &BTreeMap<Address, Cleared>) -> DataCopy {
        let resources = self.published.resources.iter().map(|(owner, resource)| (owner.clone(), CopiedResource { cleared: cleared.get(owner).cloned(), ..resource.clone() }));
        DataCopy { resources: resources.collect(), ..self.published.clone() }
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
    Forgetting { cleared: BTreeMap<Address, Cleared> },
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
        let load = request.work_of::<Load>()?;
        let has_ended = matches!((self, &request.state), (Self::Forgetting { .. }, State::Completed { .. }) | (Self::Undoing { .. }, State::Rejected { .. }));
        has_ended.then_some(move |state: &mut Snapshot| match self {
            Self::Forgetting { cleared } => state.publish_copy(load.published(cleared)),
            Self::Undoing { overwritten, .. } => state.abandon_copy(load.overwritten().take(*overwritten).map(|resource| resource.owner.clone()).collect()),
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

// --- [RESTORES]

pub(crate) trait RecoveryStage: Clone {
    const FIRST: Self;

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self>;

    fn withdrawn(self, withdrawal: &Withdrawal) -> Option<Self> {
        match self.clone().undo::<!>(Cause::Withdrawn(withdrawal)) {
            Undo::Stage(stage) => Some(stage),
            Undo::Nothing => Some(self),
            Undo::Irreversible => None,
        }
    }
}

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

impl Restoration {
    pub(crate) fn entries(&self) -> impl Iterator<Item = (usize, &RestoredData)> { self.entries.iter().enumerate() }

    pub(crate) fn with(&self, writes: &BTreeMap<usize, Write>, outcome: RestoreOutcome) -> impl Iterator<Item = (usize, &RestoredData)> {
        self.entries().filter(move |(index, entry)| entry.outcome(writes.get(index)) == outcome)
    }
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
    pub on: ComputeTarget,
    pub archive: Option<Archive> = None,
    pub owners: BTreeSet<Address>,
    pub borrowers: BTreeSet<EnvironmentAddress> = BTreeSet::new(),
    pub reservation: Option<Uuid> = None,
    pub change: DataChange,
    pub space: Option<RequiredSpace> = None,
    pub former_archives: Vec<FormerArchive> = Vec::new(),
}

impl RestoredData {
    pub(crate) const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { self.on.try_as_machine_ref() }

    pub(crate) const fn outcome(&self, write: Option<&Write>) -> RestoreOutcome {
        match write {
            None => RestoreOutcome::Undone,
            Some(Write::Begun) if self.change.is_staged() => RestoreOutcome::Undecided,
            Some(Write::Begun) => RestoreOutcome::Lost,
            Some(Write::Completed(_)) => RestoreOutcome::Restored,
            Some(Write::Unreached(_)) => RestoreOutcome::Unreached,
        }
    }
}

#[stored(Copy, schemars::JsonSchema)]
pub struct RequiredSpace {
    pub bytes: u64,
    pub available: Option<u64> = None,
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
        major: u16,
        bytes: u64,
        required_bytes: u64,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        excluded: BTreeSet<ExcludedExtension>,
        objects: Vec<InventoryDifference>,
    },
    Recovery {
        restoration: docker::Restoration,
        recovery: Recovery,
    },
    Server {
        #[schemars(with = "Value")]
        successor: Successor,
    },
    KeyValue {
        restoration: container::Restoration,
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
    Disk {
        volume: String,
        directory: Uuid,
    },
    Claim {
        cluster: Id<{ Kind::Cluster }>,
        claim: String,
        uid: String,
    },
}

impl DataChange {
    pub(crate) const fn is_staged(&self) -> bool {
        match self {
            Self::Postgres { .. } | Self::Recovery { .. } | Self::Server { .. } | Self::KeyValue { .. } | Self::Disk { .. } | Self::Claim { .. } => true,
            Self::Bucket { .. } | Self::Volume { .. } => false,
        }
    }

    pub(crate) const fn restoration(&self) -> Option<&docker::Restoration> { if let Self::Postgres { restoration, .. } | Self::Recovery { restoration, .. } = self { Some(restoration) } else { None } }

    pub(crate) const fn recovery(&self) -> Option<&Recovery> {
        match self {
            Self::Recovery { recovery, .. } => Some(recovery),
            Self::Server { successor } => Some(successor.recovery()),
            Self::Postgres { .. } | Self::KeyValue { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Disk { .. } | Self::Claim { .. } => None,
        }
    }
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
    Ending(CompletedRestore),
}

impl RestoreStage {
    pub(crate) const fn written(&self) -> Option<&BTreeMap<usize, Write>> {
        match self {
            Self::Exchanging { writes, .. } | Self::Resuming { writes, .. } | Self::Activating { completed: CompletedRestore { writes, .. }, .. } | Self::Ending(CompletedRestore { writes, .. }) =>
                Some(writes),
            Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) => None,
        }
    }

    pub(crate) const fn has_paused(&self) -> bool {
        match self {
            Self::Pausing(_) | Self::Sealing(_) | Self::Exchanging { .. } | Self::Resuming { .. } => true,
            Self::Reserving | Self::Loading { .. } | Self::Activating { .. } | Self::Ending(_) => false,
        }
    }

    pub(crate) const fn finishes_alone(&self) -> bool {
        match self {
            Self::Resuming { .. } | Self::Activating { .. } | Self::Ending(_) => true,
            Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) | Self::Exchanging { .. } => false,
        }
    }

    pub(super) fn exclusion(&self, environment: &Name) -> Option<String> {
        let next = if self.finishes_alone() { "A controller finishes it. Without one, repeat" } else { "Repeat" };
        self.has_paused().then(|| format!("{next} its `backup restore` command, apply its saved plan, or give it up. `backup restore {environment} --withdraw` says what that leaves"))
    }

    #[expect(clippy::unused_self, reason = "the table of kinds asks every stage for its effect")]
    pub(super) fn effect(&self, _: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (restoration, completed) = (request.work_of::<Restoration>()?, request.outputs_of::<Restoration>()?);
        let lost = restoration.with(&completed.writes, RestoreOutcome::Lost);
        let lost = NEVec::try_from_vec(lost.filter_map(|(_, entry)| Some((entry, entry.archive.as_ref()?, entry.machine()?.clone()))).collect::<Vec<_>>())?;
        Some(move |state: &mut Snapshot| {
            lost.into_iter().for_each(|(RestoredData { data, owners, .. }, archive, machine)| {
                let awaited = AwaitedArchive { reservation: request.id, store: restoration.store.clone(), source: AwaitedSource::Archive(archive.clone()), owners: owners.clone() };
                state.conditions.entry(machine).or_default().awaiting.insert(data.clone(), awaited);
            });
        })
    }
}

impl RecoveryStage for RestoreStage {
    const FIRST: Self = Self::Reserving;

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        let reason = || Some(cause.to_string());
        match (self, &cause) {
            (Self::Reserving | Self::Loading { .. }, _) => Undo::Stage(Self::Ending(CompletedRestore { withdrawn: reason(), .. })),
            (Self::Pausing(Pause { writers, .. }) | Self::Sealing(Pause { writers, .. }), _) =>
                Undo::Stage(Self::Resuming { pause: Pause { writers, .. }, writes: BTreeMap::new(), withdrawn: reason() }),
            (Self::Exchanging { .. } | Self::Resuming { .. } | Self::Activating { .. } | Self::Ending(_), Cause::Failed(_)) => Undo::Irreversible,
            (Self::Exchanging { pause, writes } | Self::Resuming { pause, writes, withdrawn: None }, Cause::Withdrawn(_)) => Undo::Stage(Self::Resuming { pause, writes, withdrawn: reason() }),
            (Self::Resuming { pause: Pause { deploys, .. }, writes, withdrawn }, Cause::Withdrawn(_)) => Undo::Stage(Self::Resuming { pause: Pause { deploys, .. }, writes, withdrawn }),
            (Self::Ending(CompletedRestore { writes, withdrawn: Some(_), .. }), Cause::Withdrawn(_)) if writes.is_empty() => Undo::Nothing,
            (Self::Activating { completed, .. } | Self::Ending(completed), Cause::Withdrawn(_)) =>
                Undo::Stage(Self::Ending(CompletedRestore { withdrawn: completed.withdrawn.or_else(reason), ..completed })),
        }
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
    Completed(Option<Proof>),
    Unreached(Option<Proof>),
}

impl Write {
    pub(crate) const fn proof(&self) -> Option<&Proof> { if let Self::Completed(proof) | Self::Unreached(proof) = self { proof.as_ref() } else { None } }
}

#[stored(derive_more::From, strum::EnumTryAs)]
pub enum Proof {
    Copy(Box<RestoredCopy>),
    Server(Box<RecoveredServer>),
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
    pub resuming: Vec<Control>,
    pub owner: Address,
}

#[stored(Default)]
pub struct CompletedRestore {
    pub writes: BTreeMap<usize, Write> = BTreeMap::new(),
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
    #[display("was being exchanged, and ends whole, with its former contents or the restored ones")]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! {
    Infrastructure:
    Archive, BucketRestore, Capacity, Control, Discarded, Engine, ExcludedExtension, InventoryDifference, RecoveredServer, Recovery, RestoredCopy, Subject, Successor,
    Withheld<Store>, docker::Cleared, docker::Restoration, container::Restoration,
}
