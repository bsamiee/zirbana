use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use zirbana_machine::commands::Privilege;

use crate::schedule::Schedule;
use crate::supervision::{Attempts, Check, Limits, Logs, Restart, Scope, Start, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize, derive_more::Display)]
#[display("`{name}` in {scope} scope")]
pub struct ServiceId {
    pub name: String,
    pub scope: Scope,
}

impl ServiceId {
    #[must_use]
    pub const fn new(name: String, scope: Scope) -> Self { Self { name, scope } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub id: ServiceId,
    pub program: String,
    pub arguments: Vec<String> = Vec::new(),
    pub upload: Option<PathBuf> = None,
    pub environment: BTreeMap<String, String> = BTreeMap::new(),
    pub environment_file: Option<PathBuf> = None,
    pub working_directory: Option<PathBuf> = None,
    pub user: Option<String> = None,
    pub limits: Limits = Limits { .. },
    pub logs: Option<Logs> = None,
    pub after: BTreeSet<String> = BTreeSet::new(),
    pub start: Start = Start::Login,
    pub schedule: Option<Schedule> = None,
    pub runtime_limit: Option<Duration> = None,
    pub retain_exit: bool = false,
    pub stopped: bool = false,
    pub background: bool = false,
    pub restart: Restart = Restart::Never,
    pub attempts: Attempts = Attempts::Unlimited,
    pub readiness: Option<Readiness> = None,
    pub stop: Stop = Stop { signal: None, within: <Stop>::GRACE },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum Readiness {
    Notify { within: Duration },
    Check { check: Check, within: Duration, runner: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum FileKind {
    Plist,
    Service,
    Timer,
    Env,
    Logs,
    Journal,
    Link,
    Programs,
}

impl FileKind {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> { path.extension().and_then(OsStr::to_str).and_then(|extension| extension.parse().ok()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<Scope> for Privilege {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::User => Self::User,
            Scope::System => Self::Root,
        }
    }
}

pub(crate) fn grouped<Key: Ord, Values: IntoIterator, Group: Default + Extend<Values::Item>>(pairs: impl IntoIterator<Item = (Key, Values)>) -> BTreeMap<Key, Group> {
    let mut groups = BTreeMap::<Key, Group>::new();
    for (key, values) in pairs {
        groups.entry(key).or_default().extend(values);
    }
    groups
}
