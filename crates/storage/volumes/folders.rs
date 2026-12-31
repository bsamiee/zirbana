use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use derive_more::TryIntoError;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{As, DisplayFromStr};
use uuid::Uuid;
use zirbana_machine::files::Owner;

use crate::errors::VolumeRefusal;
use crate::manifest::VersionId;
use crate::trees::Attribute;

// --- [VALUES] --------------------------------------------------------------------------

const FILES: &str = "files";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    #[serde(with = "As::<Option<DisplayFromStr>>")]
    pub owner: Option<Owner> = None,
    pub mode: Option<u32> = None,
}

// --- [KINDS]

pub impl(crate) trait Kind: Clone + PartialEq + Into<Contents> + TryFrom<Contents, Error = VolumeRefusal> + 'static {
    fn new(permissions: Permissions) -> Self;

    fn permissions(&mut self) -> &mut Permissions;

    fn current(&self) -> Option<Uuid>;

    fn folders(&self) -> BTreeSet<Uuid>;
}

// --- [DATA]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Restored {
    Copied { folder: Uuid, refused: BTreeSet<Attribute> },
    Staged(Uuid),
    Installed { former: Uuid },
}

impl Restored {
    const fn folder(&self) -> Uuid {
        match self {
            Self::Copied { folder, .. } | Self::Staged(folder) | Self::Installed { former: folder } => *folder,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Data {
    pub current: Uuid,
    pub permissions: Permissions,
    pub captures: BTreeMap<Uuid, Uuid> = BTreeMap::new(),
    pub basis: Option<Uuid> = None,
    pub restorations: BTreeMap<Uuid, Restored> = BTreeMap::new(),
    pub machine: Option<Uuid> = None,
}

impl Kind for Data {
    fn new(permissions: Permissions) -> Self { Self { current: Uuid::new_v4(), permissions, .. } }

    fn permissions(&mut self) -> &mut Permissions { &mut self.permissions }

    fn current(&self) -> Option<Uuid> { Some(self.current) }

    fn folders(&self) -> BTreeSet<Uuid> {
        let Self { current, basis, captures, restorations, .. } = self;
        iter::once(*current).chain(*basis).chain(captures.values().copied()).chain(restorations.values().map(Restored::folder)).collect()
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
    pub fn retain(&mut self, is_needed: bool, keep: SignedDuration, now: Timestamp) -> bool {
        self.unused_since = (!is_needed).then(|| self.unused_since.unwrap_or(now));
        self.unused_since.is_none_or(|since| now.duration_since(since) < keep)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dataset {
    pub versions: BTreeMap<VersionId, StoredVersion>,
    pub permissions: Permissions,
}

impl Dataset {
    pub(crate) fn renew(&mut self, id: &VersionId) -> Option<Uuid> {
        let stored = self.versions.get_mut(id)?;
        stored.unused_since = None;
        Some(stored.folder)
    }

    pub(crate) fn nearest(&self, id: &VersionId) -> Option<Uuid> {
        let alike = || self.versions.values().filter(|stored| stored.owner == self.permissions.owner).max_by_key(|stored| stored.published);
        self.versions.get(id).or_else(alike).map(|stored| stored.folder)
    }
}

impl Kind for Dataset {
    fn new(permissions: Permissions) -> Self { Self { versions: BTreeMap::new(), permissions } }

    fn permissions(&mut self) -> &mut Permissions { &mut self.permissions }

    fn current(&self) -> Option<Uuid> { None }

    fn folders(&self) -> BTreeSet<Uuid> { self.versions.values().map(|stored| stored.folder).collect() }
}

// --- [TRANSFERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display, strum::EnumString)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase")]
pub(crate) enum Direction {
    Inbound,
    Outbound,
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, derive_more::TryInto)]
#[serde(rename_all = "camelCase")]
#[try_into(error(VolumeRefusal))]
pub enum Contents {
    Data(Data),
    Dataset(Dataset),
}

impl From<TryIntoError<Contents>> for VolumeRefusal {
    fn from(TryIntoError { input, .. }: TryIntoError<Contents>) -> Self {
        match input {
            Contents::Data(_) => Self::Data,
            Contents::Dataset(_) => Self::Dataset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record<C = Contents> {
    pub(crate) owner: Value,
    pub(crate) contents: C,
    pub(crate) transfers: BTreeMap<Direction, Uuid>,
}

impl<C: Kind> Record<C> {
    pub(crate) fn folders(&self) -> BTreeSet<Uuid> { self.contents.folders().into_iter().chain(self.transfers.values().copied()).collect() }

    pub(crate) fn require_transfer(&self, folder: Uuid) -> Result<(), VolumeRefusal> { self.transfers.values().any(|transfer| *transfer == folder).ok_or(VolumeRefusal::Superseded) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn subpath(folder: Uuid) -> PathBuf { Path::new(&folder.to_string()).join(FILES) }
