use core::iter;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zirbana::names::Hostname;
use zirbana::reference::Address;
use zirbana::resource::postgres::Structure;
use zirbana_jobs::postgres::moves::{LiveLease, Preview};
use zirbana_managed_databases::servers::Source;
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::schema::catalog::{Compatibility, Work};
use zirbana_postgres::schema::changes::{Blocks, Effect};
use zirbana_postgres::schema::execution::Proposal;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::{Infrastructure, Rewrite, continuity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Observed {
    Unread { unresolved: String },
    Database(Database),
    Entrance { hostnames: BTreeSet<Hostname> },
    HostedServer { sources: Option<BTreeSet<Source>> },
    Program(Program),
    Queue(QueueMove),
    Route { addresses: Option<BTreeSet<IpAddr>> },
    Serving { alone: BTreeSet<Address> },
    Undeclared(BTreeMap<String, Storage>),
}

impl From<Schema> for Observed {
    fn from(schema: Schema) -> Self { Self::Database(Database { schema: Some(schema), ..Database::default() }) }
}

impl Observed {
    pub(crate) fn unread(reason: impl Into<String>) -> Self { Self::Unread { unresolved: reason.into() } }

    pub(crate) fn native_fields(&self) -> Value {
        match self {
            Self::HostedServer { sources } => json!({ "sources": sources }),
            Self::Unread { .. } | Self::Database(_) | Self::Entrance { .. } | Self::Program(_) | Self::Queue(_) | Self::Route { .. } | Self::Serving { .. } | Self::Undeclared(_) =>
                Value::Object(Map::new()),
        }
    }

    pub(crate) const fn schema(&self) -> Option<&Schema> { if let Self::Database(database) = self { database.schema.as_ref() } else { None } }

    pub(crate) fn remains_of(&self, reviewed: &Self) -> bool {
        match (self, reviewed) {
            (Self::Database(current), Self::Database(reviewed)) => current.remains_of(reviewed),
            (Self::Queue(current), Self::Queue(reviewed)) => current.remains_of(reviewed),
            _ => self == reviewed,
        }
    }

    pub(crate) const fn queue(&self) -> Option<&QueueMove> { if let Self::Queue(moving) = self { Some(moving) } else { None } }
}

// --- [DATABASES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Database {
    pub schema: Option<Schema>,
    pub compatibility: BTreeMap<String, Compatibility>,
    pub unserved: Vec<String>,
    pub settings: Option<BTreeMap<String, String>>,
    pub extensions: Option<BTreeMap<String, Option<String>>>,
    pub former_owners: BTreeSet<String>,
    pub logins: BTreeMap<String, Vec<String>>,
}

impl Database {
    fn remains_of(&self, Self { schema, compatibility, unserved, settings, extensions, former_owners, logins: _ }: &Self) -> bool {
        let is_continued = match (&self.schema, schema) {
            (Some(current), Some(reviewed)) => current.remains_of(reviewed),
            (current, reviewed) => current == reviewed,
        };
        let answers_alike = self.compatibility.iter().all(|(version, current)| match compatibility.get(version) {
            Some(reviewed) => current == reviewed,
            None => !matches!(current, Compatibility::Incompatible(_)),
        });
        is_continued && answers_alike && self.former_owners.is_subset(former_owners) && (&self.unserved, &self.settings, &self.extensions) == (unserved, settings, extensions)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Schema {
    Unresolved { reason: String, first: Option<Vec<PathBuf>> },
    Follows(Address),
    First(Vec<PathBuf>),
    Settled,
    Changes { first: Option<Vec<PathBuf>>, readers: Option<Vec<String>>, preparation: Vec<String>, limitations: Vec<String>, change: Option<Box<Proposal>> },
}

impl Schema {
    pub(crate) fn effects(&self, structure: Option<&Structure>) -> (Interruption, DataEffect) {
        match self {
            Self::First(_) | Self::Settled => (Interruption::None, DataEffect::Retained),
            Self::Follows(_) => (Interruption::None, permitted_loss(structure)),
            Self::Unresolved { .. } => (Interruption::Unknown, permitted_loss(structure)),
            Self::Changes { change, .. } => {
                let waiting = |Effect { blocks, work, .. }: &Effect| match (blocks, work) {
                    (Blocks::Nothing, _) => Interruption::None,
                    (Blocks::Writes, _) | (Blocks::ReadsAndWrites, Work::Definition) => Interruption::Queries,
                    (Blocks::ReadsAndWrites, Work::Scan | Work::Build | Work::Rewrite | Work::Backfill) => Interruption::Service,
                };
                let effects = change.iter().flat_map(|change| change.effects());
                let rewritten = effects.clone().any(|effect| effect.work == Work::Rewrite).then_some(DataEffect::Rewritten);
                let losses = change.iter().flat_map(|change| &change.hazards).filter_map(|hazard| loss(hazard.kind)).chain(rewritten);
                (effects.map(waiting).max().unwrap_or(Interruption::None), losses.max_by_key(|effect| *effect == DataEffect::Deleted).unwrap_or(DataEffect::Retained))
            }
        }
    }

    pub(crate) const fn is_unresolved(&self) -> bool { matches!(self, Self::Unresolved { .. }) }

    fn first(&self) -> Option<&[PathBuf]> {
        match self {
            Self::First(files) => Some(files),
            Self::Unresolved { first, .. } | Self::Changes { first, .. } => first.as_deref(),
            Self::Follows(_) | Self::Settled => None,
        }
    }

    fn remains_of(&self, reviewed: &Self) -> bool {
        let is_first = reviewed.first().is_some_and(|files| self.first() == Some(files));
        let is_continued = match (self, reviewed) {
            (Self::Changes { preparation, change, .. }, Self::Changes { preparation: known, change: former, .. }) =>
                change.as_ref().map(|change| &change.target) == former.as_ref().map(|change| &change.target) && preparation.iter().all(|statement| known.contains(statement)),
            _ => false,
        };
        *self == Self::Settled || self == reviewed || is_first || is_continued
    }
}

zirbana::Rewrite! { Infrastructure: Compatibility, LiveLease, Proposal }

// --- [QUEUES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueMove {
    pub from: continuity::Database,
    pub to: continuity::Database,
    pub senders: BTreeSet<continuity::Database>,
    pub contents: Option<QueueContents>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum QueueContents {
    Unread(String),
    Counted { holds: BTreeMap<String, u64>, deletes: BTreeMap<String, u64>, handlers: Vec<LiveLease> },
}

impl From<Preview> for QueueContents {
    fn from(Preview { holdings, losses, leases }: Preview) -> Self {
        let counted = |counts: Value| {
            let counts = if let Value::Object(counts) = counts { Some(counts) } else { None };
            counts.into_iter().flatten().filter_map(|(subject, count)| Some((subject, count.as_u64().filter(|count| *count > 0)?))).collect()
        };
        Self::Counted { holds: counted(json!(holdings)), deletes: counted(json!(losses)), handlers: leases }
    }
}

impl QueueMove {
    pub(crate) fn participants(&self) -> impl Iterator<Item = &continuity::Database> { iter::chain([&self.from, &self.to], &self.senders) }

    pub(crate) const fn data_effect(&self) -> DataEffect {
        match &self.contents {
            None | Some(QueueContents::Unread(_)) => DataEffect::Unknown,
            Some(QueueContents::Counted { deletes, .. }) if deletes.is_empty() => DataEffect::Retained,
            Some(QueueContents::Counted { .. }) => DataEffect::Deleted,
        }
    }

    fn remains_of(&self, reviewed: &Self) -> bool {
        let effect = self.data_effect();
        (&self.from, &self.to) == (&reviewed.from, &reviewed.to) && (effect == DataEffect::Retained || effect == reviewed.data_effect())
    }
}

// --- [HOSTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Program {
    pub installed: Option<String>,
    pub process: Option<String>,
    pub differs: BTreeSet<String>,
    pub readers: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Storage {
    pub kept: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn permitted_loss(structure: Option<&Structure>) -> DataEffect {
    let may_lose = structure.is_some_and(|structure| structure.allow.keys().any(|&hazard| loss(hazard).is_some()));
    if may_lose { DataEffect::Unknown } else { DataEffect::Retained }
}

const fn loss(hazard: HazardKind) -> Option<DataEffect> {
    match hazard {
        HazardKind::ExposeRows => None,
        HazardKind::AlterColumnType | HazardKind::RestartSequence => Some(DataEffect::Rewritten),
        HazardKind::DropSchema | HazardKind::DropTable | HazardKind::DropColumn | HazardKind::DropSequence | HazardKind::DropType => Some(DataEffect::Deleted),
    }
}
