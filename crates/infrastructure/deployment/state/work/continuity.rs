use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use uuid::Uuid;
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
use zirbana_provisioning::procedure::{Cause, Undo};
use zirbana_provisioning::record::Request;
use zirbana_service_manager::ServiceId;
use zirbana_valkey::Engine;
use zirbana_valkey::container::Capacity;

use super::{Infrastructure, Rewrite, Settled, Staged};
use crate::definition::disclosure::Withheld;
use crate::state::Snapshot;
use crate::state::availability::{AwaitedArchive, AwaitedSource};
use crate::state::copies::{CopiedResource, PublishedCopy};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATA]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, JsonSchema, clap::Args, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{instance}/{name}")]
pub struct Database {
    #[arg(long, required = false, requires = "name", help = "Service that holds the database, such as main")]
    pub instance: RecordedName,
    #[arg(long = "database", required = false, requires = "instance", help = "Name of the database in that service, 0 for a key-value store")]
    pub name: String,
}

// --- [ARCHIVES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
pub struct Archive;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
    pub subject: Subject,
    pub store: Store,
}

impl Staged for Submission {
    fn stage(&self) -> &'static str { "submitted" }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredArchive {
    pub archive: String,
    pub version: Option<String>,
}

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Copying {
    pub environment: Option<RecordedName>,
    pub schedules: bool,
    pub resources: BTreeSet<Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Load {
    pub id: Uuid,
    pub resources: Vec<Resource>,
    pub databases: BTreeMap<usize, docker::Restoration>,
    pub published: PublishedCopy,
}

impl Load {
    pub(crate) fn owners(&self, indexes: &BTreeSet<usize>) -> BTreeSet<Address> { indexes.iter().filter_map(|&index| Some(self.resources.get(index)?.owner.clone())).collect() }

    pub(crate) fn published(&self, cleared: &BTreeMap<Address, Cleared>) -> PublishedCopy {
        let resources = self.published.resources.iter().map(|(owner, resource)| (owner.clone(), CopiedResource { cleared: cleared.get(owner).cloned(), ..resource.clone() }));
        PublishedCopy { resources: resources.collect(), ..self.published.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resource {
    pub owner: Address,
    pub data: Data,
    pub omission: Option<Omission>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Omission {
    Tables(BTreeSet<TablePattern>),
    Names(Copies),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum LoadStage {
    Loading { written: BTreeSet<usize> },
    Exchanging,
    Forgetting { databases: BTreeMap<usize, docker::Restoration<docker::Installed>>, cleared: BTreeMap<Address, Cleared> },
    Undoing { written: BTreeSet<usize>, reason: String },
}

impl LoadStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match self {
            Self::Loading { written } => Undo::Stage(Self::Undoing { written, reason: reason(&cause) }),
            Self::Exchanging | Self::Forgetting { .. } => Undo::Irreversible,
            undoing @ Self::Undoing { .. } => Undo::Stage(undoing),
        }
    }
}

impl Staged for LoadStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }

    fn effect<'request>(&'request self, _: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        let load = <Load as super::Resource>::work(&request.work)?;
        match (self, &request.outcome.as_ref()?.result) {
            (Self::Forgetting { cleared, .. }, Ok(_)) => Some(Box::new(move |state: &mut Snapshot| state.publish_copy(load.published(cleared)))),
            (Self::Undoing { written, .. }, Err(_)) => Some(Box::new(move |state: &mut Snapshot| state.abandon_copy(&load.owners(written)))),
            (Self::Loading { .. } | Self::Exchanging | Self::Forgetting { .. } | Self::Undoing { .. }, _) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "ClearedCopy")]
pub struct Cleared {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database: Vec<docker::Cleared>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<ExcludedExtension>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<String, BTreeMap<String, u64>>")]
    pub jobs: BTreeMap<String, Discarded>,
}

// --- [RESTORES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoration {
    pub id: Uuid,
    pub backend: RecordedName,
    pub environment: RecordedName,
    #[schemars(with = "Store")]
    pub store: Withheld<Store>,
    pub scope: RestoreScope,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unsent: BTreeSet<String>,
    pub entries: Vec<RestoredData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreScope {
    Selected,
    Server,
    Databases,
    MachineRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "Entry")]
pub struct RestoredData {
    pub data: Data,
    pub source: RestoreSource,
    pub owners: BTreeSet<Address>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub borrowers: BTreeSet<EnvironmentAddress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Uuid>,
    pub change: DataChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<RequiredSpace>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_archives: Vec<FormerArchive>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequiredSpace {
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormerArchive {
    pub id: Uuid,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDifference {
    pub object: String,
    pub archive: Value,
    pub current: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum RestoreStage {
    Reserving,
    Loading { loaded: BTreeSet<usize> },
    Pausing(Pause),
    Sealing(Pause),
    Preserving(Pause),
    Exchanging { pause: Pause, exchange: Exchange },
    Resuming { pause: Pause, exchange: Exchange },
    Activating { owners: BTreeSet<Address>, completed: CompletedRestore },
    Undoing { pause: Option<Pause>, reason: String },
    Abandoning { pause: Pause, exchange: Exchange, reason: String },
}

impl RestoreStage {
    pub(crate) const fn has_paused(&self) -> bool { !matches!(self, Self::Reserving | Self::Loading { .. } | Self::Activating { .. } | Self::Undoing { pause: None, .. }) }

    pub(crate) const fn exchange(&self) -> Option<&Exchange> {
        match self {
            Self::Exchanging { exchange, .. } | Self::Resuming { exchange, .. } | Self::Abandoning { exchange, .. } => Some(exchange),
            Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) | Self::Preserving(_) | Self::Activating { .. } | Self::Undoing { .. } => None,
        }
    }

    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, &cause) {
            (Self::Reserving | Self::Loading { .. }, _) => Undo::Stage(Self::Undoing { pause: None, reason: reason(&cause) }),
            (Self::Pausing(pause) | Self::Sealing(pause) | Self::Preserving(pause), _) => Undo::Stage(Self::Undoing { pause: Some(pause), reason: reason(&cause) }),
            (Self::Exchanging { pause, exchange } | Self::Resuming { pause, exchange }, Cause::Withdrawn(_)) => Undo::Stage(Self::Abandoning { pause, exchange, reason: reason(&cause) }),
            (Self::Activating { completed, .. }, Cause::Withdrawn(_)) => {
                let withdrawn = completed.withdrawn.or_else(|| Some(reason(&cause)));
                Undo::Stage(Self::Activating { owners: BTreeSet::new(), completed: CompletedRestore { withdrawn, ..completed } })
            }
            (Self::Abandoning { pause, exchange, reason }, Cause::Withdrawn(_)) => Undo::Stage(Self::Abandoning { pause: Pause { writers: BTreeMap::new(), ..pause }, exchange, reason }),
            (Self::Undoing { pause: Some(_), reason }, Cause::Withdrawn(_)) => Undo::Stage(Self::Undoing { pause: None, reason }),
            (Self::Undoing { pause: None, .. }, Cause::Withdrawn(_)) => Undo::Nothing,
            (Self::Exchanging { .. } | Self::Resuming { .. } | Self::Activating { .. } | Self::Abandoning { .. } | Self::Undoing { .. }, Cause::Failed(_)) => Undo::Irreversible,
        }
    }
}

impl Staged for RestoreStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, environment: &Name) -> Option<String> {
        self.has_paused().then(|| format!("Repeat its `backup restore` command, apply its saved plan, or give it up with `backup restore {environment} --withdraw`"))
    }

    fn effect<'request>(&'request self, _: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        let (restoration, completed) = (<Restoration as super::Resource>::work(&request.work)?, request.outputs_of::<Restoration>()?);
        let lost = completed.outcomes.iter().filter(|(_, outcome)| **outcome == RestoreOutcome::Lost).filter_map(|(&index, _)| restoration.entries.get(index));
        let lost = lost.filter_map(|entry| Some((entry, entry.source.archive()?, entry.source.machine()?.clone())));
        let lost = NEVec::try_from_vec(lost.collect::<Vec<_>>())?;
        Some(Box::new(move |state: &mut Snapshot| {
            lost.into_iter().for_each(|(RestoredData { data, owners, .. }, archive, machine)| {
                let awaited = AwaitedArchive { reservation: request.id, store: restoration.store.clone(), source: AwaitedSource::Archive(archive.clone()), owners: owners.clone() };
                state.conditions.entry(machine).or_default().awaiting.insert(data.clone(), awaited);
            });
        }))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pause {
    pub writers: BTreeMap<Id<{ Kind::Machine }>, PausedWriters>,
    pub deploys: BTreeSet<Address>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exchange {
    pub writes: BTreeMap<usize, Write>,
    pub databases: BTreeMap<usize, docker::Restoration<docker::Installed>>,
    pub buckets: BTreeMap<usize, RevisedBucket>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Write {
    Begun,
    Completed,
    Unreached,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevisedBucket {
    pub restore: BucketRestore,
    pub former_archives: Vec<FormerArchive>,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PausedWriters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    pub containers: BTreeMap<String, Address>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub services: BTreeMap<ServiceId, PausedService>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PausedService {
    pub control: Option<ControlMode>,
    pub enabled: bool,
    pub owner: Address,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum ControlMode {
    Activation,
    Service,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompletedRestore {
    pub outcomes: BTreeMap<usize, RestoreOutcome>,
    pub databases: BTreeMap<usize, docker::Restoration<docker::Installed>>,
    pub former_archives: BTreeMap<usize, Vec<FormerArchive>>,
    pub unrelayed: BTreeSet<Database>,
    pub withdrawn: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "FormerDatabase")]
pub struct FormerData {
    pub data: Data,
    pub location: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn reason<E: Error>(cause: &Cause<'_, E>) -> String {
    match cause {
        Cause::Failed(failure) => Report::new(failure).to_string(),
        Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
    }
}
