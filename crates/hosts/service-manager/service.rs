use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zirbana_machine::commands::Privilege;

use crate::readiness::Readiness;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IDENTITY]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scope {
    User,
    System,
}

impl Scope {
    pub(crate) const ALL: [Self; 2] = [Self::User, Self::System];
}

impl From<Scope> for Privilege {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::User => Self::User,
            Scope::System => Self::Root,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("`{name}` in {scope} scope")]
pub struct ServiceId {
    pub name: String,
    pub scope: Scope,
}

impl ServiceId {
    #[must_use]
    pub const fn new(name: String, scope: Scope) -> Self { Self { name, scope } }

    pub(crate) fn is_label(name: &str) -> bool { name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@' | b':'))) }
}

// --- [DEFINITION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub id: ServiceId,
    pub program: String,
    pub arguments: Vec<String>,
    pub upload: Option<PathBuf>,
    pub environment: BTreeMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub user: Option<String>,
    pub limits: Limits,
    pub after: BTreeSet<String>,
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    pub readiness: Option<Readiness>,
    pub stop: Stop,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    pub memory: Option<NonZero<u64>>,
    pub cpus: Option<NonZero<u16>>,
    pub open_files: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Boot,
    Login,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Never,
    OnFailure,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempts {
    Unlimited,
    Count(NonZero<u32>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stop {
    pub signal: Option<Signal>,
    pub within: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "UPPERCASE")]
pub enum Signal {
    Hup,
    Int,
    Quit,
    Kill,
    Usr1,
    Usr2,
    Term,
    Winch,
}

// --- [FILES]

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub(crate) enum ServicePath {
    Unit,
    ManualUnit,
    Enablement,
    Timer,
    TimerEnablement,
    Environment,
    Uploads,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
pub enum FileKind {
    #[strum(serialize = "plist")]
    PropertyList,
    #[strum(serialize = "service")]
    Service,
    #[strum(serialize = "timer")]
    Timer,
    #[strum(serialize = "env")]
    Environment,
}

impl FileKind {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> { path.extension().and_then(OsStr::to_str).and_then(|extension| extension.parse().ok()) }

    pub(crate) const fn mode(self) -> u32 {
        match self {
            Self::Service | Self::Timer => 0o644,
            Self::PropertyList | Self::Environment => 0o600,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub kind: FileKind,
    pub bytes: Vec<u8>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn has_timer<'path>(paths: impl IntoIterator<Item = &'path PathBuf>) -> bool { paths.into_iter().any(|path| FileKind::of(path) == Some(FileKind::Timer)) }

pub(crate) fn grouped<Key: Ord, Values: IntoIterator, Group: Default + Extend<Values::Item>>(pairs: impl IntoIterator<Item = (Key, Values)>) -> BTreeMap<Key, Group> {
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}
