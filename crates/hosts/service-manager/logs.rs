use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Seek, SeekFrom};
use std::path::{self, Path, PathBuf};

use futures::future::OptionFuture;
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{BytesOrString, DefaultOnError, DisplayFromStr, OneOrMany};
use tokio::task::spawn_blocking;
use validated::Validated;
use zirbana_filesystem::existing;
use zirbana_machine::Privilege;
use zirbana_machine::{Machine, MachineError, files::Entry};

use crate::collections::grouped;
use crate::service::{FileKind, ServiceId};
use crate::supervision::{Field, Logs, Manager, Scope};
use crate::{errors::ServiceError, manager::ServiceManager};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogQuery {
    pub source: LogSource,
    pub fields: BTreeSet<String> = BTreeSet::new(),
    pub start: LogStart,
    pub follow: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSource {
    Services { ids: NEVec<ServiceId>, login: Option<String> },
    Matches(NEVec<(String, String)>),
}

impl From<ServiceId> for LogSource {
    fn from(id: ServiceId) -> Self { Self::Services { ids: NEVec::new(id), login: None } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogStart {
    Last(usize),
    Since(Timestamp),
    After(String),
}

#[derive(Debug)]
pub enum LogItem {
    Entry(LogEntry),
    Gap,
    Unreadable { cursor: Option<String>, error: MachineError },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub message: String,
    pub at: Option<Timestamp>,
    pub sent_at: Option<Timestamp>,
    pub severity: Option<Severity>,
    pub pid: Option<NonZero<u32>>,
    pub service: Option<ServiceId>,
    pub cursor: Option<String>,
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, strum::FromRepr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Severity {
    Emergency,
    Alert,
    Critical,
    Error,
    Warning,
    Notice,
    Info,
    Debug,
}

#[serde_with::serde_as]
#[derive(Deserialize)]
struct JournalEntry {
    #[serde(rename = "MESSAGE", default)]
    #[serde_as(as = "OneOrMany<BytesOrString>")]
    message: Vec<Vec<u8>>,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    #[serde_as(as = "DisplayFromStr")]
    timestamp_micros: i64,
    #[serde(rename = "SYSLOG_TIMESTAMP", default)]
    #[serde_as(as = "DefaultOnError<Option<DisplayFromStr>>")]
    sent_at: Option<Timestamp>,
    #[serde(rename = "PRIORITY", default)]
    #[serde_as(as = "DefaultOnError<Option<DisplayFromStr>>")]
    priority: Option<usize>,
    #[serde(rename = "_PID", default)]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pid: Option<NonZero<u32>>,
    #[serde(rename = "__CURSOR")]
    cursor: String,
    #[serde(flatten)]
    fields: BTreeMap<String, Value>,
}

struct Journal {
    machine: Machine,
    services: BTreeSet<ServiceId>,
    fields: BTreeSet<String>,
    saved: Option<String>,
}

impl Journal {
    fn read(&mut self, line: &[u8]) -> impl Iterator<Item = LogItem> + use<> {
        let (cursor, item) = match self.machine.decode("journal entry", line) {
            Ok(entry) => {
                let entry = self.entry(entry);
                (entry.cursor.clone(), LogItem::Entry(entry))
            }
            Err(error) => {
                let fields = self.machine.decode::<BTreeMap<String, Value>>("journal cursor", line).unwrap_or_default();
                let cursor = fields.get("__CURSOR").and_then(Value::as_str).map(str::to_owned);
                (cursor.clone(), LogItem::Unreadable { cursor, error })
            }
        };
        let saved = cursor.as_ref().and_then(|_| self.saved.take());
        let is_saved = saved.is_some() && saved == cursor;
        [saved.filter(|_| !is_saved).map(|_| LogItem::Gap), (!is_saved).then_some(item)].into_iter().flatten()
    }

    fn entry(&self, JournalEntry { message, timestamp_micros, sent_at, priority, pid, cursor, mut fields }: JournalEntry) -> LogEntry {
        let units = Scope::ALL.into_iter().flat_map(|scope| unit_fields(scope).map(|(field, _)| (scope, field)));
        let services = units.filter_map(|(scope, field)| Some(ServiceId::new(fields.get(field)?.as_str()?.strip_suffix(".service")?.to_owned(), scope)));
        let service = { services }.find(|id| self.services.contains(id));
        fields.retain(|field, _| self.fields.contains(field));
        LogEntry {
            message: String::from_utf8_lossy_owned(message.join(&b'\n')),
            at: Timestamp::from_microsecond(timestamp_micros).ok(),
            sent_at,
            severity: priority.and_then(Severity::from_repr),
            pid,
            service,
            cursor: Some(cursor),
            fields: fields.into_iter().filter_map(|(field, value)| Some((field, value.as_str()?.to_owned()))).collect(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

const fn unit_fields(scope: Scope) -> [(&'static str, Option<&'static str>); 4] {
    match scope {
        Scope::User => [("_SYSTEMD_USER_UNIT", None), ("USER_UNIT", None), ("OBJECT_SYSTEMD_USER_UNIT", Some("_UID=0")), ("COREDUMP_USER_UNIT", Some("_UID=0"))],
        Scope::System => [("_SYSTEMD_UNIT", None), ("UNIT", Some("_PID=1")), ("OBJECT_SYSTEMD_UNIT", Some("_UID=0")), ("COREDUMP_UNIT", Some("_UID=0"))],
    }
}

impl ServiceManager {
    pub async fn logs(&self, query: &LogQuery) -> Result<BoxStream<'static, Result<LogItem, MachineError>>, ServiceError> {
        match self.manager {
            Manager::Launchd => self.file_logs(query).await,
            Manager::Systemd => self.journal_logs(query).await,
        }
    }

    async fn file_logs(&self, LogQuery { source, start, follow, .. }: &LogQuery) -> Result<BoxStream<'static, Result<LogItem, MachineError>>, ServiceError> {
        let (id, count) = match (source, start) {
            (LogSource::Services { ids, login: None }, LogStart::Last(count)) if let (id, []) = ids.split_first() => (id, count.to_string()),
            (LogSource::Services { ids, .. }, _) => return Err(self.unsupported(&ids.iter().map(|id| &id.name).join(", "), Field::Logs, format!("{start:?}"))),
            (LogSource::Matches(matches), _) => return Err(self.unsupported("journal", Field::Logs, format!("{matches:?}"))),
        };
        let words = ["tail", "-n", &count].into_iter().chain(follow.then_some("-F")).map(OsString::from).chain([self.log_path(id).into()]);
        let written = self.machine.with_privilege(id.scope.into()).lines(words).await?;
        Ok(written.map_ok(|line| LogItem::Entry(LogEntry { message: String::from_utf8_lossy_owned(line), ..LogEntry::default() })).boxed())
    }

    async fn journal_logs(&self, LogQuery { source, fields, start, follow }: &LogQuery) -> Result<BoxStream<'static, Result<LogItem, MachineError>>, ServiceError> {
        const READ: [&str; 4] = ["MESSAGE", "PRIORITY", "_PID", "SYSLOG_TIMESTAMP"];
        let (services, privilege) = match source {
            LogSource::Matches(_) => (BTreeSet::new(), Privilege::Root),
            LogSource::Services { ids, login } => {
                let services = ids.iter().cloned().collect::<BTreeSet<_>>();
                let is_own = login.is_none() && services.iter().all(|id| id.scope == Scope::User);
                (services, if is_own { Privilege::User } else { Privilege::Root })
            }
        };
        let matches = match source {
            LogSource::Matches(matches) => matches.iter().map(|(field, value)| format!("{field}={value}")).collect(),
            LogSource::Services { login, .. } => self.unit_matches(&services, login.as_deref()).await?,
        };
        let from = match start {
            LogStart::Last(count) => format!("--lines={count}"),
            LogStart::Since(at) => format!("--since=@{}us", at.as_microsecond()),
            LogStart::After(cursor) => format!("--cursor={cursor}"),
        };
        let mentioned = Scope::ALL.into_iter().flat_map(unit_fields).map(|(field, _)| field);
        let output = format!("--output-fields={}", READ.into_iter().chain(mentioned).chain(fields.iter().map(String::as_str)).format(","));
        let whole = (!matches!(start, LogStart::Last(_))).then_some("--no-tail");
        let words = ["journalctl", "--quiet", "--all", "--output=json", &output, &from].into_iter().chain(whole).chain(follow.then_some("--follow"));
        let lines = self.machine.with_privilege(privilege).lines(words.chain(matches.iter().map(String::as_str))).await?;
        let saved = match start {
            LogStart::After(cursor) => Some(cursor.clone()),
            LogStart::Last(_) | LogStart::Since(_) => None,
        };
        let mut journal = Journal { machine: self.machine.clone(), services, fields: fields.clone(), saved };
        Ok(lines.map_ok(move |line| stream::iter(journal.read(&line).map(Ok))).try_flatten().boxed())
    }

    async fn unit_matches(&self, services: &BTreeSet<ServiceId>, login: Option<&str>) -> Result<Vec<String>, ServiceError> {
        let user = services.iter().find(|id| id.scope == Scope::User).map(|_| self.uid(login));
        let uid = OptionFuture::from(user).await.transpose()?;
        let groups = services.iter().flat_map(|ServiceId { name, scope }| {
            let owner = uid.filter(|_| *scope == Scope::User).map(|uid| format!("_UID={uid}"));
            unit_fields(*scope).map(|(field, sender)| iter::once(format!("{field}={name}.service")).chain(owner.clone()).chain(sender.map(str::to_owned)).collect::<Vec<_>>())
        });
        Ok(Itertools::intersperse(groups, vec!["+".to_owned()]).flatten().collect())
    }
}

// --- [ROTATION]

impl ServiceManager {
    pub async fn rotate_logs(&self, prefix: &str, scope: Scope) -> Result<(), NEVec<ServiceError>> {
        let units = match self.manager {
            Manager::Systemd => return Ok(()),
            Manager::Launchd => self.read_units(scope, prefix).await?,
        };
        let installed = units.keys().filter(|path| matches!(FileKind::of(path), Some(FileKind::Plist | FileKind::Journal))).filter_map(|path| path.file_stem()?.to_str());
        let limits = installed.map(|name| {
            let id = ServiceId::new(name.to_owned(), scope);
            let rotation = match units.get(&self.state_path(&id, "logs")) {
                Some(Entry::File(bytes)) => self.machine.decode(&format!("log limits of {id}"), bytes)?,
                _ => Logs::default(),
            };
            Ok((self.log_path(&id), rotation))
        });
        let limits = limits.collect::<Result<BTreeMap<_, _>, ServiceError>>()?;
        let (folder, prefix) = (self.folders(scope).logs.clone(), prefix.to_owned());
        let rotating = spawn_blocking(move || {
            let is_owned = |log: &Path| log.extension() == Some(OsStr::new("log")) && log.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with(&prefix));
            let owned = log_generations(&folder).map_err(ServiceError::from)?.into_iter().filter(|(log, _)| is_owned(log));
            let outcomes = owned.map(|(log, archives)| match limits.get(&log) {
                Some(limits) => limits.rotate_files(&log, &archives),
                None => archives.iter().map(|&generation| archive(&log, generation)).chain([log.clone()]).try_for_each(remove_if_present),
            });
            outcomes.map(|outcome| outcome.map_err(ServiceError::from)).collect::<Validated<(), _>>().ok()
        });
        rotating.await.map_err(io::Error::from).map_err(ServiceError::from)?
    }
}

impl Logs {
    pub fn rotate(&self, log: &Path) -> io::Result<()> {
        let log = path::absolute(log)?;
        log_generations(log.parent().ok_or(ErrorKind::InvalidFilename)?)?.get(&log).map_or(Ok(()), |archives| self.rotate_files(&log, archives))
    }

    fn rotate_files(&self, log: &Path, archives: &BTreeSet<u32>) -> io::Result<()> {
        let limit = self.max_files.get();
        archives.iter().filter(|generation| !(1..limit).contains(*generation)).try_for_each(|&generation| remove_if_present(archive(log, generation)))?;
        if existing(fs_err::metadata(log))?.is_none_or(|file| file.len() <= self.max_size.get()) {
            return Ok(());
        }
        let mut live = fs_err::OpenOptions::new().read(true).write(true).open(log)?;
        if limit > 1 {
            let staged = archive(log, 0);
            fs_err::copy(log, &staged).inspect_err(|_| drop(remove_if_present(staged.clone())))?;
            let mut copy = fs_err::OpenOptions::new().append(true).open(staged)?;
            copy.sync_all()?;
            let shifted = (1..limit - 1).take_while(|generation| archives.contains(generation)).last().unwrap_or(0);
            (0..=shifted).rev().try_for_each(|generation| fs_err::rename(archive(log, generation), archive(log, generation + 1)))?;
            live.seek(SeekFrom::Start(copy.metadata()?.len()))?;
            io::copy(&mut live, &mut copy)?;
        }
        live.set_len(0)
    }
}

fn archive(log: &Path, generation: u32) -> PathBuf { log.with_added_extension(generation.to_string()) }

fn remove_if_present(file: PathBuf) -> io::Result<()> { existing(fs_err::remove_file(file)).map(drop) }

fn log_generations(folder: &Path) -> io::Result<BTreeMap<PathBuf, BTreeSet<u32>>> {
    let files = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|file| {
        let file = file.path();
        let generation = file.extension().and_then(OsStr::to_str).and_then(|digits| digits.parse::<u32>().ok().filter(|number| number.to_string() == digits));
        (if generation.is_some() { file.with_extension("") } else { file }, generation)
    });
    Ok(grouped(files.collect::<io::Result<Vec<_>>>()?))
}
