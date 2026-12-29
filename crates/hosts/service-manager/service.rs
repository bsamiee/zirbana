use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_machine::commands::Privilege;

use crate::files::File;
use crate::schedule::{Schedule, Timing};
use crate::supervision::{Attempts, Check, Field, Limits, Logs, Manager, Reload, Restart, Scope, ServiceReload, Signal, Start, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[display("`{name}` in {scope} scope")]
pub struct ServiceId {
    pub name: String,
    pub scope: Scope,
}

impl ServiceId {
    #[must_use]
    pub const fn new(name: String, scope: Scope) -> Self { Self { name, scope } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct Service {
    pub id: ServiceId,
    pub program: String,
    pub arguments: Vec<String> = Vec::new(),
    pub upload: Option<PathBuf> = None,
    pub environment: BTreeMap<String, String> = BTreeMap::new(),
    pub environment_file: Option<PathBuf> = None,
    #[serde(with = "crate::files")]
    pub files: BTreeMap<PathBuf, File> = BTreeMap::new(),
    pub working_directory: Option<PathBuf> = None,
    pub while_exists: Option<PathBuf> = None,
    pub user: Option<String> = None,
    pub limits: Limits = Limits { .. },
    pub logs: Option<Logs> = None,
    pub after: BTreeSet<String> = BTreeSet::new(),
    pub start: Activation = Activation::Automatic,
    pub schedule: Option<Schedule> = None,
    pub runtime_limit: Option<Duration> = None,
    pub retain_exit: bool = false,
    pub background: bool = false,
    pub restart: Restart = Restart::Never,
    pub attempts: Attempts = Attempts::Unlimited,
    pub readiness: Option<Readiness> = None,
    pub reload: ServiceReload = ServiceReload::Program(Reload::Signal(Signal::Hup)),
    pub stop: Stop = Stop { signal: None, within: <Stop>::GRACE },
}

impl Service {
    pub(crate) fn unsupported(&self, manager: Manager) -> impl Iterator<Item = (Field, String)> {
        let Self { id: ServiceId { scope, .. }, environment_file, user, limits: Limits { memory, cpus, files }, logs, after, schedule, attempts, readiness, reload, stop, .. } = self;
        let zone = schedule.as_ref().and_then(|schedule| match &schedule.timing {
            Timing::Calendar { zone, .. } => zone.as_ref(),
            Timing::Interval(_) => None,
        });
        let settings = [
            (Field::User, user.clone()),
            (Field::EnvironmentFile, environment_file.as_ref().map(|path| path.display().to_string())),
            (Field::Memory, memory.map(|bytes| bytes.to_string())),
            (Field::Cpus, cpus.map(|count| count.to_string())),
            (Field::OpenFiles, files.map(|limit| limit.to_string())),
            (Field::Logs, logs.map(|logs| logs.max_size.to_string())),
            (Field::After, after.first().map(|_| after.iter().join(", "))),
            (Field::Attempts, if let Attempts::Count(count) = attempts { Some(count.to_string()) } else { None }),
            (Field::Notify, readiness.as_ref().filter(|readiness| matches!(readiness, Readiness::Notify { .. })).map(|_| "notify".to_owned())),
            (Field::NotifyReload, (*reload == ServiceReload::Notify).then(|| "notify".to_owned())),
            (Field::StopSignal, stop.signal.filter(|signal| *signal != Signal::Term).map(|signal| format!("SIG{signal}"))),
            (Field::TimeZone, zone.map(|zone| format!("{zone:?}"))),
        ];
        settings.into_iter().filter(move |(field, _)| !manager.honors(*scope, *field)).filter_map(|(field, found)| Some((field, found?)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum Activation {
    Automatic,
    OnRequest,
    Stopped,
}

impl From<Start> for Activation {
    fn from(start: Start) -> Self {
        match start {
            Start::Boot | Start::Login => Self::Automatic,
            Start::Manual => Self::OnRequest,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum Readiness {
    Notify { within: Duration },
    Check { check: Check, within: Duration, runner: Vec<String> },
}

impl Readiness {
    pub(crate) const fn start_limit(readiness: Option<&Self>) -> Duration {
        match readiness {
            None => Duration::from_secs(90),
            Some(Self::Notify { within }) => *within,
            Some(Self::Check { within, .. }) => within.saturating_add(<Stop>::GRACE),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum FileKind {
    Plist,
    Service,
    Timer,
    Env,
    Record,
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
