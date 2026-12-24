use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use zirbana_machine::commands::Privilege;

use crate::supervision::{Attempts, Check, Limits, Logs, Restart, Scope, Start, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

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
    pub logs: Option<Logs>,
    pub after: BTreeSet<String>,
    pub start: Start,
    pub restart: Restart,
    pub attempts: Attempts,
    pub readiness: Option<Readiness>,
    pub stop: Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Notify { within: Duration },
    Check { check: Check, within: Duration, runner: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
pub enum FileKind {
    #[strum(serialize = "plist")]
    PropertyList,
    #[strum(serialize = "service")]
    Service,
    #[strum(serialize = "timer")]
    Timer,
    #[strum(serialize = "env")]
    Environment,
    #[strum(serialize = "logs")]
    Logs,
    #[strum(serialize = "journal")]
    Journal,
}

impl FileKind {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> { path.extension().and_then(OsStr::to_str).and_then(|extension| extension.parse().ok()) }

    pub(crate) const fn mode(self) -> u32 {
        match self {
            Self::Service | Self::Timer | Self::Logs => 0o644,
            Self::PropertyList | Self::Environment | Self::Journal => 0o600,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn has_timer<'path>(paths: impl IntoIterator<Item = &'path PathBuf>) -> bool { paths.into_iter().any(|path| FileKind::of(path) == Some(FileKind::Timer)) }

pub(crate) fn grouped<Key: Ord, Values: IntoIterator, Group: Default + Extend<Values::Item>>(pairs: impl IntoIterator<Item = (Key, Values)>) -> BTreeMap<Key, Group> {
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}
