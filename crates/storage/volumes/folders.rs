use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_with::{As, DisplayFromStr};
use uuid::Uuid;
use zirbana_machine::files::Owner;

use crate::manifest::VersionId;
use crate::trees::Attributes;

// --- [VALUES] --------------------------------------------------------------------------

const FILES: &str = "files";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contents {
    Data,
    Versions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    #[serde(with = "As::<Option<DisplayFromStr>>")]
    pub owner: Option<Owner> = None,
    pub mode: Option<u32> = None,
}

// --- [DATA]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Restored {
    Copied(Uuid),
    Staged(Uuid),
    Installed { former: Uuid },
}

impl Restored {
    pub(crate) const fn folder(self) -> Uuid {
        match self {
            Self::Copied(folder) | Self::Staged(folder) | Self::Installed { former: folder } => folder,
        }
    }

    pub(crate) const fn is_complete(self) -> bool { matches!(self, Self::Staged(_) | Self::Installed { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataFolders {
    pub current: Uuid,
    pub snapshots: BTreeMap<Uuid, Uuid>,
    pub copy: Option<Uuid>,
    pub restorations: BTreeMap<Uuid, Restored>,
    pub permissions: Permissions,
    pub machine: Option<Uuid>,
    pub attributes: Attributes,
}

impl DataFolders {
    fn all(&self) -> impl Iterator<Item = Uuid> {
        let restored = self.restorations.values().map(|restored| restored.folder());
        iter::once(self.current).chain(self.copy).chain(self.snapshots.values().copied()).chain(restored)
    }
}

// --- [VERSIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredVersion {
    pub folder: Uuid,
    pub files: usize,
    pub bytes: u64,
    #[serde(with = "As::<Option<DisplayFromStr>>")]
    pub owner: Option<Owner>,
    pub published: Timestamp,
    pub unused_since: Option<Timestamp>,
}

impl StoredVersion {
    pub fn retain(&self, is_needed: bool, keep: SignedDuration, now: Timestamp) -> Option<Self> {
        let unused_since = (!is_needed).then(|| self.unused_since.unwrap_or(now));
        let is_expired = unused_since.is_some_and(|since| now.duration_since(since) >= keep);
        (!is_expired).then(|| Self { unused_since, ..self.clone() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestoredVersion {
    Staged(VersionId, StoredVersion),
    Installed(VersionId),
}

impl RestoredVersion {
    pub(crate) const fn id(&self) -> VersionId {
        match self {
            Self::Staged(id, _) | Self::Installed(id) => *id,
        }
    }

    const fn folder(&self) -> Option<Uuid> {
        match self {
            Self::Staged(_, stored) => Some(stored.folder),
            Self::Installed(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionFolders {
    pub versions: BTreeMap<VersionId, StoredVersion>,
    pub restorations: BTreeMap<Uuid, RestoredVersion>,
    pub permissions: Permissions,
}

impl VersionFolders {
    fn all(&self) -> impl Iterator<Item = Uuid> { iter::chain(self.versions.values().map(|stored| stored.folder), self.restorations.values().filter_map(RestoredVersion::folder)) }

    pub(crate) fn renew(&mut self, id: &VersionId) -> Option<Uuid> {
        let stored = self.versions.get_mut(id)?;
        stored.unused_since = None;
        Some(stored.folder)
    }

    pub(crate) fn admit(&mut self, id: VersionId, stored: StoredVersion) {
        if self.renew(&id).is_none() {
            self.versions.insert(id, stored);
        }
    }

    pub(crate) fn newest(&self) -> Option<Uuid> {
        let alike = self.versions.values().filter(|stored| stored.owner == self.permissions.owner);
        alike.max_by_key(|stored| stored.published).map(|stored| stored.folder)
    }
}

// --- [VOLUMES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum Folders {
    Data(DataFolders),
    Versions(VersionFolders),
}

impl Folders {
    pub(crate) fn new(contents: Contents, permissions: Permissions) -> Self {
        match contents {
            Contents::Data =>
                Self::Data(DataFolders { current: Uuid::new_v4(), snapshots: BTreeMap::new(), copy: None, restorations: BTreeMap::new(), permissions, machine: None, attributes: Attributes::ALL }),
            Contents::Versions => Self::Versions(VersionFolders { versions: BTreeMap::new(), restorations: BTreeMap::new(), permissions }),
        }
    }

    pub(crate) fn all(&self) -> BTreeSet<Uuid> {
        match self {
            Self::Data(folders) => folders.all().collect(),
            Self::Versions(folders) => folders.all().collect(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) name: String,
    pub(crate) created: Timestamp,
    pub(crate) folders: Option<Folders>,
    pub(crate) transfer: Option<Uuid>,
}

impl Record {
    pub(crate) fn named(&self) -> BTreeSet<Uuid> { self.folders.iter().flat_map(Folders::all).chain(self.transfer).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn subpath(folder: Uuid) -> PathBuf { Path::new(&folder.to_string()).join(FILES) }
