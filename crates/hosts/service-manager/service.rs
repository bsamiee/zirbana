use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::base64::Base64;
use serde_with::{As, DisplayFromStr};
use zirbana_machine::Privilege;
use zirbana_machine::files::{Content, Owner, Source};

use crate::schedule::{Schedule, Timing, duration};
use crate::supervision::{Attempts, Check, Field, Limits, Logs, Manager, OnChange, Reload, Restart, Scope, ServiceReload, Signal, Start, Stop};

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
    #[serde(serialize_with = "serialize_files", deserialize_with = "deserialize_files")]
    pub files: BTreeMap<PathBuf, File> = BTreeMap::new(),
    pub working_directory: Option<PathBuf> = None,
    pub while_exists: Option<PathBuf> = None,
    pub user: Option<String> = None,
    pub limits: Limits = Limits { .. },
    pub logs: Option<Logs> = None,
    pub after: BTreeSet<String> = BTreeSet::new(),
    pub start: Activation = Activation::Automatic,
    pub trigger: Trigger = Trigger::Continuous { .. },
    pub runtime_limit: Option<Duration> = None,
    pub background: bool = false,
    pub stop: Stop = Stop { signal: None, within: <Stop>::GRACE },
}

impl Service {
    pub(crate) fn unsupported(&self, manager: Manager) -> impl Iterator<Item = (Field, String)> {
        let Self { id: ServiceId { scope, .. }, environment_file, user, limits: Limits { memory, cpus, files }, logs, after, trigger, stop, .. } = self;
        let triggered = match trigger {
            Trigger::Continuous { attempts, readiness, watchdog, reload, .. } => vec![
                (Field::Attempts, if let Attempts::Count(count) = attempts { Some(count.to_string()) } else { None }),
                (Field::Notify, matches!(readiness, Some(Readiness::Notify { .. })).then(|| "notify".to_owned())),
                (Field::Watchdog, watchdog.map(duration)),
                (Field::NotifyReload, (*reload == ServiceReload::Notify).then(|| "notify".to_owned())),
            ],
            Trigger::Schedule { schedule: Schedule { timing: Timing::Calendar { zone, .. }, .. }, .. } => vec![(Field::TimeZone, zone.as_ref().map(|zone| format!("{zone:?}")))],
            Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(_), .. }, .. } => Vec::new(),
        };
        let settings = [
            (Field::User, user.clone()),
            (Field::EnvironmentFile, environment_file.as_ref().map(|path| path.display().to_string())),
            (Field::Memory, memory.map(|bytes| bytes.to_string())),
            (Field::Cpus, cpus.map(|count| count.to_string())),
            (Field::OpenFiles, files.map(|limit| limit.to_string())),
            (Field::Logs, logs.map(|logs| logs.max_size.to_string())),
            (Field::After, after.first().map(|_| after.iter().join(", "))),
            (Field::StopSignal, stop.signal.filter(|signal| *signal != Signal::Term).map(|signal| format!("SIG{signal}"))),
        ];
        settings.into_iter().chain(triggered).filter(move |(field, _)| !manager.honors(*scope, *field)).filter_map(|(field, value)| Some((field, value?)))
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct File {
    #[serde(with = "As::<Base64>")]
    pub bytes: Vec<u8>,
    pub mode: u32 = 0o600,
    #[serde(with = "As::<Option<DisplayFromStr>>")]
    pub owner: Option<Owner> = None,
    pub on_change: OnChange = OnChange::Restart,
}

impl fmt::Debug for File {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { bytes, mode, owner, on_change } = self;
        formatter.debug_struct("File").field("length", &bytes.len()).field("mode", &format_args!("{mode:#o}")).field("owner", owner).field("on_change", on_change).finish_non_exhaustive()
    }
}

impl From<&File> for Content {
    fn from(File { bytes, mode, owner, .. }: &File) -> Self { Self::File { source: Source::Bytes(bytes.clone().into()), mode: *mode, owner: owner.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum Trigger {
    Continuous {
        restart: Restart = Restart::Never,
        attempts: Attempts = Attempts::Unlimited,
        readiness: Option<Readiness> = None,
        watchdog: Option<Duration> = None,
        reload: ServiceReload = ServiceReload::Program(Reload::Signal(Signal::Hup)),
        retain_exit: bool = false,
    },
    Schedule {
        schedule: Schedule,
        retries: bool = false,
    },
}

impl Trigger {
    #[must_use]
    pub const fn schedule(&self) -> Option<&Schedule> {
        match self {
            Self::Continuous { .. } => None,
            Self::Schedule { schedule, .. } => Some(schedule),
        }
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

fn serialize_files<S: Serializer>(files: &BTreeMap<PathBuf, File>, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Exposed<'file>(#[serde(serialize_with = "File::serialize")] &'file File);
    serializer.collect_map(files.iter().map(|(path, file)| (path, Exposed(file))))
}

fn deserialize_files<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<PathBuf, File>, D::Error> {
    #[derive(Deserialize)]
    struct Stored(#[serde(deserialize_with = "File::deserialize")] File);
    BTreeMap::<PathBuf, Stored>::deserialize(deserializer).map(|files| files.into_iter().map(|(path, Stored(file))| (path, file)).collect())
}

impl From<Scope> for Privilege {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::User => Self::User,
            Scope::System => Self::Root,
        }
    }
}
